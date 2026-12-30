//! The pilot's own tests, moved out of pair.rs (#2062).

use super::*;
use crate::collab::{ResolvedSpan, relay_serve};
use crate::lsp::manager::is_on_path;
use std::sync::atomic::{AtomicBool, Ordering};

// Live smoke of the WHOLE local backend — the real seat_local worker,
// fence machine, collab apply, and owner convergence — against a real
// Anthropic-compatible endpoint. Gated so the normal suite/CI skips it.
//
//   CROFT_SPIKE_OLLAMA=1 \
//   CROFT_SPIKE_OLLAMA_URL=http://localhost:11434 \
//   CROFT_SPIKE_OLLAMA_MODEL=qwen3-coder:30b \
//   cargo test --release ollama_live -- --nocapture --ignored
#[test]
#[ignore = "needs a live Ollama; run explicitly with CROFT_SPIKE_OLLAMA=1"]
fn ollama_live_smoke_drives_seat_local_end_to_end() {
    if std::env::var("CROFT_SPIKE_OLLAMA").is_err() {
        eprintln!("skip: set CROFT_SPIKE_OLLAMA=1 to run the live smoke");
        return;
    }
    let url =
        std::env::var("CROFT_SPIKE_OLLAMA_URL").unwrap_or_else(|_| "http://localhost:11434".into());
    let model =
        std::env::var("CROFT_SPIKE_OLLAMA_MODEL").unwrap_or_else(|_| "qwen3-coder:30b".into());

    let harness = OwnerHarness::start("def greet(name):\n    return \"hi \" + name\n");
    let pilot = seat_local(&harness.socket, None, "pilot", &url, None, &model, None).unwrap();
    send_turn(
        &pilot.state,
        &pilot.sink,
        "@demo.txt Rewrite greet to return the f-string f\"Hello, {name}!\" \
         instead of concatenation, using an EDIT fence.",
    )
    .unwrap();
    let end = pilot
        .turn_rx
        .recv_timeout(Duration::from_secs(300))
        .expect("turn ends");
    assert!(!end.is_error, "turn failed: {}", end.text);
    harness.wait_until("the f-string edit to converge", |h| {
        h.doc().is_some_and(|d| d.contains("f\"Hello, {name}!\""))
    });
    let doc = harness.doc().unwrap();
    assert!(
        !doc.contains("+ name"),
        "the old concatenation must be gone:\n{doc}"
    );
    pilot.shutdown();
}

// ---------------------------------------------------------------------------
// Shared harnesses and helpers
// ---------------------------------------------------------------------------

/// Bounded poll toward `expected` through a contention-lossy accessor,
/// returning the last value read. The host's UI-tick reads are
/// deliberately imprecise under momentary pump contention
/// (`notes_snapshot` serves its stale cache on a contended try_lock,
/// `is_busy` answers busy on a lost `lock_briefly` race), so a one-shot
/// read of a state-final value can flake on a starved runner. The
/// deadline only bounds a real regression.
fn settle<T: PartialEq>(expected: &T, mut read: impl FnMut() -> T) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let got = read();
        if &got == expected || Instant::now() >= deadline {
            return got;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A relay plus a pumping owner session that serves `demo.txt`,
/// collecting every owner-side event for the assertions.
struct OwnerHarness {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    owner: Arc<Mutex<CollabSession>>,
    events: Arc<Mutex<Vec<CollabEvent>>>,
    stop: Arc<AtomicBool>,
    pump: Option<std::thread::JoinHandle<()>>,
}

impl OwnerHarness {
    fn start(text: &'static str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("p.collab.sock");
        {
            let s = socket.clone();
            std::thread::spawn(move || {
                let _ = relay_serve(&s);
            });
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let owner = loop {
            if let Some(ch) = CollabChannel::connect(&socket, CollabRole::Owner) {
                break CollabSession::new(ch, "owner".into());
            }
            assert!(Instant::now() < deadline, "relay never came up");
            std::thread::sleep(Duration::from_millis(10));
        };
        let owner = Arc::new(Mutex::new(owner));
        let events: Arc<Mutex<Vec<CollabEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let pump = {
            let (owner, events, stop) = (owner.clone(), events.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    {
                        let mut o = owner.lock().unwrap();
                        let ev = o.poll(|_| Some(text.to_string()));
                        events.lock().unwrap().extend(ev);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
        };
        Self {
            _dir: dir,
            socket,
            owner,
            events,
            stop,
            pump: Some(pump),
        }
    }

    fn doc(&self) -> Option<String> {
        self.owner
            .lock()
            .unwrap()
            .doc_text("demo.txt")
            .map(str::to_string)
    }

    fn wait_until(&self, what: &str, mut cond: impl FnMut(&Self) -> bool) {
        // A liveness backstop, generous on purpose: the python3 helper
        // and relay round trips race the parallel suite's load (#47),
        // and a tight ceiling here measured the machine, not croft.
        let deadline = Instant::now() + Duration::from_secs(60);
        while !cond(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn stream_states(&self) -> Vec<(String, bool)> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                CollabEvent::StreamState { name, active, .. } => Some((name.clone(), *active)),
                _ => None,
            })
            .collect()
    }

    fn remote_edit_count(&self) -> usize {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, CollabEvent::RemoteEdit { .. }))
            .count()
    }

    fn carets(&self) -> Vec<(String, usize, usize)> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                CollabEvent::Caret { name, row, col, .. } => Some((name.clone(), *row, *col)),
                _ => None,
            })
            .collect()
    }
}

impl Drop for OwnerHarness {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(p) = self.pump.take() {
            let _ = p.join();
        }
    }
}

/// Drain an entire HTTP request (headers + Content-Length body) before
/// answering: answering after the first read races the client's body
/// write — closing early RSTs the socket and eats the response.
fn drain_http_request(sock: &mut std::net::TcpStream) -> Vec<u8> {
    let mut req = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = sock.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        req.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&req).to_ascii_lowercase();
        if let Some(head_end) = text.find("\r\n\r\n") {
            let content_length = text[..head_end]
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if req.len() >= head_end + 4 + content_length {
                break;
            }
        }
    }
    req
}

/// A one-shot Anthropic-SSE stub: accepts one connection, drains the
/// request, and streams `deltas` as `content_block_delta`/`text_delta`
/// events followed by `message_stop`, closing to end the stream.
fn serve_sse_once(deltas: &[&'static str]) -> (String, std::thread::JoinHandle<()>) {
    let mut body = String::new();
    for d in deltas {
        let ev = json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "text_delta", "text": d },
        });
        body.push_str(&format!("event: content_block_delta\ndata: {ev}\n\n"));
    }
    body.push_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
    serve_http_once(format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
         connection: close\r\n\r\n{body}"
    ))
}

/// One-shot HTTP stub answering `resp` verbatim after draining the whole
/// request (headers + Content-Length body), per the SSE-stub trap.
fn serve_http_once(resp: String) -> (String, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let _ = drain_http_request(&mut sock);
        let _ = sock.write_all(resp.as_bytes());
    });
    (base_url, server)
}

/// A multi-request HTTP stub for a server that speaks only the OpenAI wire:
/// `/v1/messages` is a route-level 404, `/v1/chat/completions` streams
/// `deltas` in OpenAI SSE and ends with `[DONE]`. Serves `connections`
/// requests, recording each request line's path.
fn serve_openai_only(
    deltas: &[&'static str],
    connections: usize,
) -> (
    String,
    std::sync::Arc<Mutex<Vec<String>>>,
    std::thread::JoinHandle<()>,
) {
    let (base_url, paths, _bodies, server) =
        serve_openai_only_recording(deltas.to_vec(), connections);
    (base_url, paths, server)
}

/// [`serve_openai_only`] that also keeps each request's `(path, body)`.
#[allow(clippy::type_complexity)]
fn serve_openai_only_recording(
    deltas: Vec<&'static str>,
    connections: usize,
) -> (
    String,
    std::sync::Arc<Mutex<Vec<String>>>,
    std::sync::Arc<Mutex<Vec<(String, Value)>>>,
    std::thread::JoinHandle<()>,
) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let paths = std::sync::Arc::new(Mutex::new(Vec::new()));
    let seen = paths.clone();
    let bodies = std::sync::Arc::new(Mutex::new(Vec::new()));
    let seen_bodies = bodies.clone();
    let mut sse = String::new();
    for d in deltas {
        let ev = json!({ "choices": [{ "index": 0, "delta": { "content": d } }] });
        sse.push_str(&format!("data: {ev}\n\n"));
    }
    let fin = json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }] });
    sse.push_str(&format!("data: {fin}\n\ndata: [DONE]\n\n"));
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        for i in 0..connections {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut sock = loop {
                match listener.accept() {
                    Ok((sock, _)) => {
                        sock.set_nonblocking(false).unwrap();
                        break sock;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "serve_openai_only_recording timed out waiting for connection {}/{connections}",
                            i + 1
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("accept failed: {e}"),
                }
            };
            let req = drain_http_request(&mut sock);
            let text = String::from_utf8_lossy(&req);
            let path = text
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("")
                .to_string();
            seen.lock().unwrap().push(path.clone());
            let body = text.split("\r\n\r\n").nth(1).unwrap_or("");
            seen_bodies.lock().unwrap().push((
                path.clone(),
                serde_json::from_str(body).unwrap_or(Value::Null),
            ));
            let resp = if path == "/v1/chat/completions" {
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                     connection: close\r\n\r\n{sse}"
                )
            } else {
                String::from(
                    "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\n\
                     connection: close\r\n\r\n{\"error\":\"Not Found\"}",
                )
            };
            let _ = sock.write_all(resp.as_bytes());
        }
    });
    (base_url, paths, bodies, server)
}

/// A guest PairState over the harness relay plus the same pump thread
/// the seated pilot runs (bootstraps only land when someone polls).
fn pumped_state(
    harness: &OwnerHarness,
) -> (
    Arc<Mutex<PairState>>,
    Arc<AtomicBool>,
    std::thread::JoinHandle<()>,
) {
    let session = connect_session(&harness.socket, "pilot").unwrap();
    let state = Arc::new(Mutex::new(PairState::new(session, None)));
    let stop = Arc::new(AtomicBool::new(false));
    let pump = {
        let (state, stop) = (state.clone(), stop.clone());
        let sink = TurnSink::Claude(Arc::new(Mutex::new(None)));
        std::thread::spawn(move || {
            let req_id = AtomicU64::new(0);
            while !stop.load(Ordering::Relaxed) {
                pump_session(&state, &sink, &req_id);
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };
    (state, stop, pump)
}

/// Manually poll `state` until `file` receives its bootstrap from the owner.
fn wait_live(state: &Mutex<PairState>, file: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut st = state.lock().unwrap();
        let _ = st.session.poll(|_| None);
        if st.session.is_live(file) {
            break;
        }
        drop(st);
        assert!(Instant::now() < deadline, "{file} never went live");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Write `FAKE_CLAUDE` inside `harness`'s tempdir and build a `python3`
/// command for `mode`, returning `(cmd, stdin_log_path)`.
fn fake_claude_cmd(harness: &OwnerHarness, mode: &str) -> (Command, PathBuf) {
    let script = harness._dir.path().join("fake_claude.py");
    std::fs::write(&script, FAKE_CLAUDE).unwrap();
    let log = harness._dir.path().join("stdin.log");
    let mut cmd = Command::new("python3");
    cmd.arg(&script).arg(&log).arg(mode);
    (cmd, log)
}

/// Spawn the pilot against the scripted claude on a background thread
/// (it blocks until the turn ends and its input hits EOF).
fn spawn_pilot(
    harness: &OwnerHarness,
    mode: &str,
) -> (std::thread::JoinHandle<Result<()>>, PathBuf) {
    let (cmd, log) = fake_claude_cmd(harness, mode);
    let socket = harness.socket.clone();
    let handle = std::thread::spawn(move || {
        let pilot = seat_pilot(&socket, "pilot", cmd, None)?;
        run_pilot(
            pilot,
            "pilot",
            Some("fix demo.txt".into()),
            &mut std::io::Cursor::new(Vec::new()),
        )
    });
    (handle, log)
}

/// Poll `host` until a turn ends, returning every event seen on the way.
fn wait_turn_done(host: &mut crate::pair_host::PairHost) -> Vec<crate::pair::PairEvent> {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut events = Vec::new();
    while !events
        .iter()
        .any(|e| matches!(e, crate::pair::PairEvent::TurnDone { .. }))
    {
        assert!(Instant::now() < deadline, "no TurnDone; saw {events:?}");
        events.extend(host.poll());
        std::thread::sleep(Duration::from_millis(10));
    }
    events
}

/// Feed `input` to a fresh machine in `chunk`-sized pieces plus finish,
/// collecting every event.
fn run_chunks(input: &str, chunk: usize) -> Vec<FenceEvent> {
    let mut m = FenceMachine::new();
    let mut events = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    for piece in chars.chunks(chunk) {
        let s: String = piece.iter().collect();
        events.extend(m.push(&s));
    }
    events.extend(m.finish());
    events
}

/// Concatenated body text of every EditBody event.
fn body_of(events: &[FenceEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            FenceEvent::EditBody(s) => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

/// Concatenated commentary of every Commentary event.
fn commentary_of(events: &[FenceEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            FenceEvent::Commentary(s) => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

/// Concatenated body of every NoteBody event.
fn note_body_of(events: &[FenceEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            FenceEvent::NoteBody(s) => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Providers, prompts, composers, and Claude CLI transport
// ---------------------------------------------------------------------------

/// `resolve_claude_in` uses the bare name on PATH and falls back to an
/// absolute path in probed install dirs on a stripped GUI PATH; the
/// Claude TurnSink encodes stream-json user messages onto child stdin.
#[test]
fn claude_cli_resolution_and_stdin_sink() {
    use std::os::unix::fs::PermissionsExt;

    assert_eq!(
        resolve_claude_in(true, &[]).as_deref(),
        Some("claude"),
        "an on-PATH claude spawns by bare name"
    );
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(
        resolve_claude_in(false, &[empty.path().to_path_buf()]),
        None
    );
    let dir = tempfile::tempdir().unwrap();
    let claude = dir.path().join("claude");
    std::fs::write(&claude, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let got = resolve_claude_in(false, &[dir.path().to_path_buf()]).unwrap();
    assert_eq!(got, claude.to_string_lossy());
    assert!(
        Path::new(&got).is_absolute(),
        "GUI launch must get an absolute path, got {got}"
    );

    // Claude TurnSink stream-json framing via `cat` echo.
    let mut child = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn cat");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let sink = TurnSink::Claude(Arc::new(Mutex::new(Some(stdin))));
    sink.send_user("hello\nworld").unwrap();
    let TurnSink::Claude(w) = &sink else {
        unreachable!()
    };
    w.lock().unwrap().take(); // EOF so cat exits
    let mut line = String::new();
    std::io::BufReader::new(stdout)
        .read_line(&mut line)
        .unwrap();
    let _ = child.wait();
    let v: Value = serde_json::from_str(&line).expect("one stream-json line");
    assert_eq!(v["type"], "user");
    assert_eq!(v["message"]["role"], "user");
    assert_eq!(v["message"]["content"], "hello\nworld");
}

/// Provider record parsing (`local`/`ollama` vs `claude`) and system prompt
/// invariants: Claude uses the shared prompt verbatim, Local appends whole-line
/// fence guidance, shared prompt teaches NOTE/yield/reply rules (#1965), and
/// numbered "line" references always name the 1-based gutter line (#1966).
#[test]
fn provider_parsing_and_system_prompt_invariants() {
    for name in ["local", "ollama"] {
        assert_eq!(
            Provider::from_record(Some(name), Some("http://h:1")),
            Provider::Local {
                base_url: "http://h:1".into(),
                context: None
            },
            "{name}"
        );
        assert!(crate::pair::is_local(Some(name)));
    }
    assert_eq!(
        Provider::from_record(Some("claude"), None),
        Provider::Claude
    );
    assert!(!crate::pair::is_local(None));

    assert_eq!(system_prompt(&Provider::Claude), PAIR_SYSTEM_PROMPT);
    let local_prompt = system_prompt(&Provider::Local {
        base_url: String::from("http://localhost:11434"),
        context: None,
    });
    assert!(local_prompt.starts_with(PAIR_SYSTEM_PROMPT));
    assert!(
        local_prompt.contains("<start_row>-<end_row>"),
        "suffix must teach the two-integer whole-line header"
    );

    for needle in [
        "«NOTE <file>:<row>»",
        "«NOTE demo.txt:4»",
        "COMMENT-ONLY",
        "- A reply turn answers one of your notes",
        "N|",
        "0-based row",
        "row N is line N+1",
    ] {
        assert!(
            PAIR_SYSTEM_PROMPT.contains(needle),
            "system prompt missing {needle:?}"
        );
    }

    // #1966: every numbered "line" in the prompt is preceded by "gutter ".
    for text in local_prompt.lines() {
        for (at, _) in text.match_indices("line") {
            let after = &text[at + "line".len()..];
            let after = after.strip_prefix('s').unwrap_or(after);
            let numbered = after
                .strip_prefix(' ')
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
            if numbered {
                assert!(
                    text[..at].ends_with("gutter "),
                    "a 0-based row called a line: {text}"
                );
            }
        }
    }
    for example in [
        "row 0 of demo.txt, your partner's gutter line 1",
        "rows 3-4 of src/lib.rs, gutter lines 4-5",
        "row 4 of demo.txt, gutter line 5",
        "row 1 (gutter line 2)",
    ] {
        assert!(
            local_prompt.contains(example),
            "missing example {example:?}"
        );
    }
}

/// Turn composers (ask, reply, yield, task, pending note) carry numbered
/// buffers, selection/diff context, edit permissions (#1965), gutter line
/// numbers beside 0-based rows (#1966), and always name the target file.
#[test]
fn turn_composers_format_context_gutter_lines_and_rules() {
    // Ask turn: range with selection and single line without selection.
    let range = compose_ask_turn(
        "src/a.rs",
        (3, 5),
        "let x = 1;\nlet y = 2;",
        "simplify these",
        "l0\nl1\nl2\nlet x = 1;\nmid\nlet y = 2;",
    );
    for needle in [
        "simplify these",
        "at lines 3-5 (0-based; lines 4-6 in your partner's gutter)",
        "--- SELECTED LINES ---",
        "let y = 2;",
        "0|l0",
        "3|let x = 1;",
    ] {
        assert!(
            range.contains(needle),
            "range ask missing {needle:?}: {range}"
        );
    }
    assert!(
        !range.contains("lines 3-5 (0-based)."),
        "bare 0-based rows: {range}"
    );

    let one = compose_ask_turn("src/a.rs", (4, 4), "", "why is this here", "a\nb\nc\nd\ne");
    assert!(
        one.contains("at line 4 (0-based; line 5 in your partner's gutter)"),
        "{one}"
    );
    assert!(
        !one.contains("line 4 (0-based)."),
        "bare 0-based row: {one}"
    );
    assert!(!one.contains("--- SELECTED LINES ---"));
    assert!(one.contains("4|e"));

    // Reply turn (#1965, #1966): note context, edit-capable, gutter line + row re-anchor.
    let reply = compose_reply_turn(
        "demo.txt",
        4,
        "this loop allocates per iteration",
        "is that actually hot?",
        "a\nb\nc\nd\ne",
    );
    for needle in [
        "replied to your note on demo.txt at line 4 (0-based; line 5 in your partner's gutter)",
        "this loop allocates per iteration",
        "is that actually hot?",
        "If their reply asks you to make a change, make it with EDIT fences",
        "a NOTE re-anchored to row 4 continues this box",
        "0|a\n1|b",
    ] {
        assert!(reply.contains(needle), "reply missing {needle:?}: {reply}");
    }
    assert!(!reply.contains("COMMENT-ONLY") && !reply.contains("will be discarded"));
    assert!(!reply.contains("line 4 (0-based)."));
    assert!(!reply.contains("re-anchoring to line 4"));

    // Yield turn: comment-only, optional diff block.
    let with_diff = compose_yield_turn(
        "src/a.rs",
        "line one\nline 2\n",
        Some("@@ -1,2 +1,2 @@\n line one\n-line two\n+line 2\n"),
    );
    assert!(with_diff.contains("COMMENT-ONLY"));
    assert!(with_diff.contains("--- CHANGES SINCE YOUR LAST LOOK ---"));
    assert!(with_diff.contains("+line 2"));
    assert!(with_diff.contains("0|line one"));

    let first_look = compose_yield_turn("src/a.rs", "just this\n", None);
    assert!(first_look.contains("COMMENT-ONLY"));
    assert!(!first_look.contains("--- CHANGES SINCE YOUR LAST LOOK ---"));

    // Task turn always names target file even when bootstrap failed + pending note prefix.
    let live = compose_turn_text("fix the error", Some("src/a.rs"), Some("body"));
    assert!(live.contains("--- CURRENT BUFFER (src/a.rs) ---") && live.contains("body"));
    let dead = compose_turn_text("fix the error", Some("src/a.rs"), None);
    assert!(dead.contains("src/a.rs") && dead.contains("fix the error"));
    let noted = with_pending_note(Some("stream was cancelled".into()), "task".into());
    assert!(noted.starts_with("stream was cancelled") && noted.contains("task"));
}

/// #1926: the navigator's claude loads only the user's own settings, so
/// a workspace's `.claude/settings.json` hooks never run; its built-in
/// tools are exactly Read, Grep and Glob; and those carry no allow rule,
/// so `dontAsk` keeps them inside the workspace.
#[test]
fn the_navigator_claude_cannot_reach_past_the_workspace() {
    let cfg = PairConfig {
        socket: PathBuf::from("/nonexistent/relay.sock"),
        workspace: std::env::temp_dir(),
        name: String::from("claude"),
        model: None,
        task: None,
        provider: Provider::Claude,
    };
    let cmd = claude_command(&cfg).expect("claude command");
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let value_of = |flag: &str| {
        let at = args
            .iter()
            .position(|a| a == flag)
            .unwrap_or_else(|| panic!("{flag} missing from {args:?}"));
        args[at + 1].clone()
    };
    assert_eq!(value_of("--setting-sources"), "user");
    assert_eq!(value_of("--tools"), "Read,Grep,Glob");
    assert_eq!(value_of("--permission-mode"), "dontAsk");
    let allowed: Vec<String> = value_of("--allowedTools")
        .split(',')
        .map(|t| t.trim().to_string())
        .collect();
    assert!(
        allowed.iter().all(|t| t.starts_with("mcp__croft-collab__")),
        "a bare built-in allow rule matches every path: {allowed:?}"
    );
    assert!(args.iter().any(|a| a == "--strict-mcp-config"));
}

// ---------------------------------------------------------------------------
// Fence machine and offset/coordinate math
// ---------------------------------------------------------------------------

/// Streaming EDIT and NOTE fences parse identically across arbitrary delta
/// splits (down to 1 char), stream incrementally, and support multiple and
/// coexisting EDIT/NOTE fences in one turn.
#[test]
fn fence_streaming_parses_edit_and_note_across_arbitrary_splits() {
    let edit_input = "I will fix the loop.\n\
                      «EDIT src/f.rs:3:0-5:10»\n\
                      for x in xs {\n    go(x);\n}\n\
                      «END»\n\
                      Done.\n";
    for chunk in [1, 2, 3, 7, edit_input.len()] {
        let events = run_chunks(edit_input, chunk);
        let start = events
            .iter()
            .find_map(|e| match e {
                FenceEvent::EditStart { file, start, end } => Some((file.clone(), *start, *end)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no EditStart at chunk {chunk}"));
        assert_eq!(
            start,
            ("src/f.rs".to_string(), (3, 0), (5, 10)),
            "chunk {chunk}"
        );
        assert_eq!(
            body_of(&events),
            "for x in xs {\n    go(x);\n}",
            "chunk {chunk}"
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, FenceEvent::EditEnd))
                .count(),
            1,
            "chunk {chunk}"
        );
        let commentary = commentary_of(&events);
        assert!(
            commentary.contains("I will fix the loop.") && commentary.contains("Done."),
            "chunk {chunk}"
        );
        assert!(!commentary.contains("«EDIT"), "chunk {chunk}");
    }
    let single_char_bodies = run_chunks(edit_input, 1)
        .iter()
        .filter(|e| matches!(e, FenceEvent::EditBody(_)))
        .count();
    assert!(
        single_char_bodies > 1,
        "body must stream, got {single_char_bodies} event(s)"
    );

    let note_input = "Look at this.\n\
                      «NOTE src/f.rs:12»\n\
                      the caller in cli.rs:88\nstill expects Config\n\
                      «END»\n\
                      trailing\n";
    for chunk in [1, 3, 7, note_input.len()] {
        let events = run_chunks(note_input, chunk);
        let start = events
            .iter()
            .find_map(|e| match e {
                FenceEvent::NoteStart { file, row } => Some((file.clone(), *row)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no NoteStart at chunk {chunk}"));
        assert_eq!(start, ("src/f.rs".to_string(), 12), "chunk {chunk}");
        assert_eq!(
            note_body_of(&events),
            "the caller in cli.rs:88\nstill expects Config",
            "chunk {chunk}"
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, FenceEvent::NoteEnd))
                .count(),
            1,
            "chunk {chunk}"
        );
        let commentary = commentary_of(&events);
        assert!(
            commentary.contains("Look at this.") && commentary.contains("trailing"),
            "chunk {chunk}"
        );
        assert!(!commentary.contains("«NOTE"), "chunk {chunk}");
    }

    // Multiple EDIT fences in one turn with commentary between them.
    let multi = "«EDIT a:0:0-0:0»\nfirst\n«END»\n\
                 between\n\
                 «EDIT b:1:2-3:4»\nsecond\n«END»\n";
    let events = run_chunks(multi, 2);
    let starts: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            FenceEvent::EditStart { file, .. } => Some(file.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(starts, ["a", "b"]);
    assert_eq!(body_of(&events), "firstsecond");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, FenceEvent::EditEnd))
            .count(),
        2
    );
    assert!(commentary_of(&events).contains("between"));

    // Coexisting EDIT and NOTE fences in one turn.
    let mixed = "«EDIT a.rs:0:0-0:0»\nnew\n«END»\n\
                 «NOTE b.rs:4»\nremark\n«END»\n";
    let events = run_chunks(mixed, 2);
    assert_eq!(body_of(&events), "new");
    assert_eq!(note_body_of(&events), "remark");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, FenceEvent::EditEnd))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, FenceEvent::NoteEnd))
            .count(),
        1
    );
}

/// Fence header parsing: whole-line ranges replace entire rows, filenames with
/// colons/dashes bind coordinates rightmost, malformed EDIT/NOTE headers (and
/// truncated 4-int headers) degrade to commentary, and valid unterminated
/// header tails never leak protocol residue into commentary.
#[test]
fn fence_headers_whole_line_ranges_and_malformed_degradation() {
    match parse_header("«EDIT demo.txt:3-5»") {
        Some(FenceEvent::EditStart { file, start, end }) => {
            assert_eq!(file, "demo.txt");
            assert_eq!(start, (3, 0));
            assert_eq!(end, (5, usize::MAX));
        }
        other => panic!("expected whole-line EditStart, got {other:?}"),
    }
    match parse_header("«EDIT a-b:c.rs:10:2-11:0»") {
        Some(FenceEvent::EditStart { file, start, end }) => {
            assert_eq!(file, "a-b:c.rs");
            assert_eq!((start, end), ((10, 2), (11, 0)));
        }
        other => panic!("expected colon/dash EditStart, got {other:?}"),
    }
    assert!(parse_header("«EDIT src/f.rs:3:0-5»").is_none());

    // Whole-line replacement on the spike buffer replaces the entire row.
    let buffer = "def greet(name):\n    return \"hi \" + name\n";
    let events = run_chunks(
        "«EDIT greet.py:1-1»\n    return f\"Hello, {name}!\"\n«END»\n",
        3,
    );
    let (start, end) = events
        .iter()
        .find_map(|e| match e {
            FenceEvent::EditStart { start, end, .. } => Some((*start, *end)),
            _ => None,
        })
        .expect("whole-line fence opens an edit");
    let lines: Vec<String> = buffer.split('\n').map(String::from).collect();
    let (s, e) = range_bytes(&lines, start, end);
    assert_eq!(
        format!("{}{}{}", &buffer[..s], body_of(&events), &buffer[e..]),
        "def greet(name):\n    return f\"Hello, {name}!\"\n"
    );

    // Malformed EDIT headers stay commentary.
    for bad in [
        "«EDIT src/f.rs:3:0-5»\nbody\n«END»\n",
        "«EDIT src/f.rs»\nbody\n«END»\n",
        "«EDIT src/f.rs:a:0-5:10»\nbody\n«END»\n",
        "«EDIT»\nbody\n«END»\n",
    ] {
        let events = run_chunks(bad, 5);
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, FenceEvent::EditStart { .. })),
            "{bad:?} must not start an edit"
        );
        assert!(
            commentary_of(&events).contains("body"),
            "{bad:?}: the un-fenced body is commentary"
        );
    }

    // Malformed NOTE headers stay commentary.
    for bad in [
        "«NOTE src/f.rs»\nbody\n«END»\n",
        "«NOTE src/f.rs:x»\nbody\n«END»\n",
        "«NOTE :3»\nbody\n«END»\n",
        "«NOTE»\nbody\n«END»\n",
    ] {
        let events = run_chunks(bad, 5);
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, FenceEvent::NoteStart { .. })),
            "{bad:?} must not start a note"
        );
    }

    // Valid unterminated header tails are dropped; malformed tails stay commentary.
    let mut m = FenceMachine::new();
    let mut events = m.push("thinking\n«NOTE src/f.rs:12»");
    events.extend(m.finish());
    let commentary = commentary_of(&events);
    assert!(commentary.contains("thinking") && !commentary.contains("«NOTE"));

    let mut events = m.push("«EDIT src/f.rs:0:0-0:5»");
    events.extend(m.finish());
    assert!(!commentary_of(&events).contains("«EDIT"));

    let mut events = m.push("«EDIT garbage");
    events.extend(m.finish());
    assert!(commentary_of(&events).contains("«EDIT garbage"));
}

/// Fence termination and abort boundaries: END strips exactly one separating
/// newline, ignores suffixed markers in body lines, closes at EOF with no
/// trailing newline, and aborts unterminated EDIT/NOTE fences cleanly.
#[test]
fn fence_end_markers_and_unterminated_aborts() {
    let trailing_blank = "«EDIT f:0:0-0:0»\nabc\n\n«END»\n";
    for chunk in [1, 4, trailing_blank.len()] {
        assert_eq!(
            body_of(&run_chunks(trailing_blank, chunk)),
            "abc\n",
            "chunk {chunk}"
        );
    }

    let suffixed_end = "«EDIT f:0:0-0:0»\nkeep «END»ish\n«END»\n";
    for chunk in [1, 3, suffixed_end.len()] {
        assert_eq!(
            body_of(&run_chunks(suffixed_end, chunk)),
            "keep «END»ish",
            "chunk {chunk}"
        );
    }

    let mut m = FenceMachine::new();
    let mut events = m.push("«EDIT f:0:0-0:0»\nbody\n«END»");
    events.extend(m.finish());
    assert!(events.iter().any(|e| matches!(e, FenceEvent::EditEnd)));
    assert_eq!(body_of(&events), "body");

    // Unterminated EDIT aborts at finish and leaves machine reusable.
    let mut events = m.push("«EDIT f:0:0-0:0»\npartial body");
    events.extend(m.finish());
    assert!(events.iter().any(|e| matches!(e, FenceEvent::EditAbort)));
    let mut next = m.push("plain text\n");
    next.extend(m.finish());
    assert!(commentary_of(&next).contains("plain text"));

    // Unterminated NOTE aborts at finish without ending.
    let mut events = m.push("«NOTE f.rs:3»\nhalf a thought");
    events.extend(m.finish());
    assert!(events.iter().any(|e| matches!(e, FenceEvent::NoteAbort)));
    assert!(!events.iter().any(|e| matches!(e, FenceEvent::NoteEnd)));
}

/// A line that looks like a marker but is not well-formed is reported, and a
/// closer with a slip (`«END` without its `»`) leaves the fence unclosed.
/// Ordinary prose with guillemets is not a marker.
#[test]
fn a_marker_that_is_not_well_formed_is_reported() {
    let malformed = |events: &[FenceEvent]| {
        events
            .iter()
            .filter(|e| matches!(e, FenceEvent::Malformed(_)))
            .count()
    };
    for bad in [
        "«NOTE src/f.rs:3\nbody\n«END»\n",
        "«EDIT src/f.rs:0-0\nbody\n«END»\n",
        "<<<NOTE src/f.rs:3>>>\nbody\n<<<END>>>\n",
        "«END\n",
    ] {
        let events = run_chunks(bad, 4);
        assert!(malformed(&events) >= 1, "{bad:?} must be reported");
        assert!(
            !events.iter().any(|e| matches!(
                e,
                FenceEvent::EditStart { .. } | FenceEvent::NoteStart { .. }
            )),
            "{bad:?} must not open a fence"
        );
    }
    for prose in [
        "She said «yes» and left.\n",
        "«quoted» at the start of a line\n",
        "an « END » in the middle\n",
    ] {
        assert_eq!(malformed(&run_chunks(prose, 4)), 0, "{prose:?} is prose");
    }
    // A closer with a slip never closes: the note aborts, nothing anchors.
    let events = run_chunks("«NOTE f.rs:1»\nbody\n«END\n", 4);
    assert!(events.iter().any(|e| matches!(e, FenceEvent::NoteAbort)));
    assert!(!events.iter().any(|e| matches!(e, FenceEvent::NoteEnd)));

    // A broken closer followed by another block: the first edit is aborted
    // and reported, the second one opens and closes on its own.
    for chunk in [1, 4, 1000] {
        let events = run_chunks(
            "«EDIT a.cpp:3-3»\nint x;\n«END\nafter\n«EDIT a.cpp:9-9»\ntwo\n«END»\n",
            chunk,
        );
        let starts = events
            .iter()
            .filter(|e| matches!(e, FenceEvent::EditStart { .. }))
            .count();
        let ends = events
            .iter()
            .filter(|e| matches!(e, FenceEvent::EditEnd))
            .count();
        let aborts = events
            .iter()
            .filter(|e| matches!(e, FenceEvent::EditAbort))
            .count();
        assert_eq!((starts, ends, aborts), (2, 1, 1), "chunk {chunk}");
        assert_eq!(malformed(&events), 1, "chunk {chunk}");
        let body: String = events
            .iter()
            .filter_map(|e| match e {
                FenceEvent::EditBody(b) => Some(b.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(body, "int x;two", "chunk {chunk}: no marker text in a body");
    }
    // A new header straight after an unclosed one opens its block, with no
    // malformed report (the header itself is fine).
    let events = run_chunks("«NOTE f.rs:1»\nbody\n«NOTE f.rs:2»\nb2\n«END»\n", 3);
    assert_eq!(malformed(&events), 0);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, FenceEvent::NoteAbort))
            .count(),
        1
    );
    assert!(events.iter().any(|e| matches!(e, FenceEvent::NoteEnd)));

    // The last line of a reply, with no newline, is judged too.
    let mut machine = FenceMachine::new();
    let mut events = machine.push("fine\n«NOTE f.rs:1");
    events.extend(machine.finish());
    assert_eq!(malformed(&events), 1);
}

/// Anchor-shift math (`shift_offset`, sequence replay, `shift_notes`),
/// multibyte `range_bytes`, and `note_offset` EOF clamping.
#[test]
fn offset_shifting_and_coordinate_conversion() {
    for (label, at, deleted, inserted, expected) in [
        ("insert before", 2, 0, "abc", 13),
        ("delete ending at offset", 6, 4, "", 6),
        ("straddle with insert", 8, 6, "Z", 9),
        ("replace after offset", 10, 3, "wxyz", 10),
        ("insert exactly at offset", 10, 0, "Q", 11),
    ] {
        let span = ResolvedSpan {
            at,
            deleted,
            inserted: inserted.into(),
        };
        assert_eq!(shift_offset(10, &span), expected, "{label}");
    }

    // Sequence replay across a stream region keeps start <= anchor.
    let (mut start, mut anchor) = (20usize, 30usize);
    let spans = [
        ResolvedSpan {
            at: 0,
            deleted: 0,
            inserted: "aaaaa".into(),
        },
        ResolvedSpan {
            at: 40,
            deleted: 5,
            inserted: String::new(),
        },
        ResolvedSpan {
            at: 23,
            deleted: 5,
            inserted: String::new(),
        },
    ];
    for span in &spans {
        start = shift_offset(start, span);
        anchor = shift_offset(anchor, span);
    }
    assert_eq!((start, anchor), (23, 30));

    // shift_notes affects only the edited file.
    let mut notes = vec![
        Note {
            id: 1,
            file: "a.rs".into(),
            offset: 10,
            body: "n1".into(),
        },
        Note {
            id: 2,
            file: "b.rs".into(),
            offset: 10,
            body: "n2".into(),
        },
    ];
    let note_spans = [
        ResolvedSpan {
            at: 0,
            deleted: 0,
            inserted: "abc".into(),
        },
        ResolvedSpan {
            at: 40,
            deleted: 2,
            inserted: String::new(),
        },
    ];
    shift_notes(&mut notes, "a.rs", &note_spans);
    assert_eq!(notes[0].offset, 13);
    assert_eq!(notes[1].offset, 10, "other file's note must not move");

    // Multibyte range_bytes matches collab::byte_offset.
    let lines: Vec<String> = ["let s = \"héllo\";", "next"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let (s, e) = range_bytes(&lines, (0, 10), (1, 2));
    assert_eq!(s, crate::collab::byte_offset(&lines, 0, 10));
    assert_eq!(e, crate::collab::byte_offset(&lines, 1, 2));
    assert!(s < e);

    // Note anchor row clamps past EOF.
    let two_lines: Vec<String> = ["ab", "cd"].iter().map(|s| s.to_string()).collect();
    assert_eq!(note_offset(&two_lines, 0), 0);
    assert_eq!(note_offset(&two_lines, 1), 3);
    assert_eq!(note_offset(&two_lines, 99), 3);
}

// ---------------------------------------------------------------------------
// Local HTTP/SSE backend and auth policy
// ---------------------------------------------------------------------------

/// The environment credential only ever travels to https or loopback
/// destinations; a cleartext remote hop (including userinfo tricks) gets
/// the harmless placeholder.
#[test]
fn the_credential_never_rides_cleartext_to_a_remote_host() {
    use local::auth_for;

    let placeholder = (String::from("croft"), None);
    let authed = (String::from("t"), Some(String::from("Bearer t")));
    for (label, url, key, expected) in [
        (
            "remote http host",
            "http://box:8080",
            Some("secret"),
            &placeholder,
        ),
        (
            "localhost suffix spoof",
            "http://localhost.evil.com:80",
            Some("secret"),
            &placeholder,
        ),
        (
            "userinfo spoof",
            "http://localhost:pass@evil.example",
            Some("secret"),
            &placeholder,
        ),
        (
            "missing credential on loopback",
            "http://localhost:11434",
            None,
            &placeholder,
        ),
        (
            "localhost http",
            "http://localhost:11434",
            Some("t"),
            &authed,
        ),
        (
            "127.0.0.1 http",
            "http://127.0.0.1:11434",
            Some("t"),
            &authed,
        ),
        (
            "any 127.x loopback",
            "http://127.0.0.2:11434",
            Some("t"),
            &authed,
        ),
        ("ipv6 loopback", "http://[::1]:11434", Some("t"), &authed),
        ("remote https", "https://gw.example.com", Some("t"), &authed),
    ] {
        assert_eq!(&auth_for(url, key), expected, "{label}");
    }
}

#[test]
fn model_list_and_turn_trust_the_test_ca() {
    crate::net::tests::with_test_ca(|| {
        let url = crate::net::tests::https_reply(r#"{"data":[{"id":"fixture"}]}"#);
        let list = super::models::fetch(&url).unwrap();
        assert_eq!(list[0].id, "fixture");

        let base = crate::net::tests::https_reply(
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        super::models::remember_failure_for_test(&base);
        let harness = OwnerHarness::start("fixture");
        let (state, stop, pump) = pumped_state(&harness);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut messages = vec![json!({"role":"user","content":"test"})];
        local::stream_turn(
            &base,
            "fixture",
            PAIR_SYSTEM_PROMPT,
            &mut messages,
            &state,
            &tx,
        );
        stop.store(true, Ordering::Relaxed);
        pump.join().unwrap();
        let end = rx.try_recv().unwrap();
        assert!(!end.is_error);
        assert_eq!(messages[1]["content"], "hello");
    });
}

/// Offline slice of the local backend: one canned `/v1/messages` SSE turn
/// streams a fenced edit through the real fence machine into the owner's
/// replica, announces StreamState active BEFORE the first edit and inactive
/// AFTER the last edit (#1207), appends conversation history, and ends cleanly.
#[test]
fn stream_turn_applies_a_fenced_edit_and_orders_stream_state() {
    let harness = OwnerHarness::start("hello world");
    let (state, stop, pump) = pumped_state(&harness);
    let (base_url, server) = serve_sse_once(&[
        "Let me fix that.\n",
        "«EDIT demo.txt:0:6-0:11",
        "»\n",
        "streamed",
        " edit",
        "\n«END»\nDone.\n",
    ]);

    let (turn_tx, turn_rx) = std::sync::mpsc::channel();
    let mut messages = vec![json!({ "role": "user", "content": "fix demo.txt" })];
    local::stream_turn(
        &base_url,
        "test-model",
        PAIR_SYSTEM_PROMPT,
        &mut messages,
        &state,
        &turn_tx,
    );
    server.join().unwrap();

    harness.wait_until("the streamed edit to converge", |h| {
        h.doc().as_deref() == Some("hello streamed edit")
    });
    harness.wait_until("the stream to end", |h| {
        h.events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, CollabEvent::StreamState { active: false, .. }))
    });
    assert!(
        harness.remote_edit_count() >= 3,
        "the edit must arrive as multiple streamed ops, got {}",
        harness.remote_edit_count()
    );
    {
        let events = harness.events.lock().unwrap();
        let announced = events
            .iter()
            .position(|e| matches!(e, CollabEvent::StreamState { active: true, .. }))
            .expect("the stream is announced");
        let first_edit = events
            .iter()
            .position(|e| matches!(e, CollabEvent::RemoteEdit { .. }))
            .expect("the stream edits");
        let last_edit = events
            .iter()
            .rposition(|e| matches!(e, CollabEvent::RemoteEdit { .. }))
            .unwrap();
        let ended = events
            .iter()
            .position(|e| matches!(e, CollabEvent::StreamState { active: false, .. }))
            .expect("the stream ends");
        assert!(
            announced < first_edit,
            "announced at {announced}, first edit at {first_edit}"
        );
        assert!(
            last_edit < ended,
            "last edit at {last_edit}, ended at {ended}"
        );
    }
    let end = turn_rx.try_recv().expect("turn ended");
    assert!(!end.is_error && !end.cancelled);
    assert_eq!(messages.len(), 2, "assistant reply appended");
    assert_eq!(messages[1]["role"], "assistant");
    assert!(
        messages[1]["content"]
            .as_str()
            .unwrap()
            .contains("«EDIT demo.txt:0:6-0:11»"),
        "conversation history carries the fence verbatim"
    );
    assert!(!state.lock().unwrap().turn_active());
    stop.store(true, Ordering::Relaxed);
    pump.join().unwrap();
}

/// Every local transport/protocol error mode fails the turn cleanly, unlatches
/// `turn_active`, pops the unanswered user message so conversation history
/// stays balanced, and surfaces actionable details (dead port, 404 body,
/// refused 302 redirect without forwarding credentials, mid-stream drop,
/// `max_tokens` truncation, malformed SSE JSON).
#[test]
fn stream_turn_error_modes_fail_cleanly_and_balance_conversation() {
    let harness = OwnerHarness::start("hello world");
    let (state, stop, pump) = pumped_state(&harness);
    let (turn_tx, turn_rx) = std::sync::mpsc::channel();

    let dead_url = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    let partial_delta = json!({
        "type": "content_block_delta",
        "index": 0,
        "delta": { "type": "text_delta", "text": "half a rep" },
    });
    let trunc_md = json!({
        "type": "message_delta",
        "delta": { "stop_reason": "max_tokens" },
    });

    let cases: [(&str, Option<String>, &str, &str); 6] = [
        ("dead endpoint", None, "test-model", dead_url.as_str()),
        (
            "mid-stream drop",
            Some(format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                 connection: close\r\n\r\nevent: content_block_delta\ndata: {partial_delta}\n\n"
            )),
            "test-model",
            "message_stop",
        ),
        (
            "http 404 body",
            Some(String::from(
                "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\n\
                 connection: close\r\n\r\n{\"error\":\"model 'qwn3' not found, try pulling it\"}",
            )),
            "qwn3",
            "not found, try pulling it",
        ),
        (
            "max_tokens truncation",
            Some(format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                 connection: close\r\n\r\n\
                 event: content_block_delta\ndata: {partial_delta}\n\n\
                 event: message_delta\ndata: {trunc_md}\n\n\
                 event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
            )),
            "test-model",
            "truncated",
        ),
        (
            "malformed SSE JSON",
            Some(String::from(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                 connection: close\r\n\r\ndata: {not json\n\n\
                 event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            )),
            "test-model",
            "malformed",
        ),
        (
            "refused 302 redirect",
            Some(String::from(
                "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:1/v1/messages\r\n\
                 connection: close\r\n\r\n",
            )),
            "test-model",
            "302",
        ),
    ];

    for (label, response, model, expected_needle) in cases {
        let (base_url, server) = match response {
            Some(resp) => {
                let (u, h) = serve_http_once(resp);
                (u, Some(h))
            }
            None => (dead_url.clone(), None),
        };
        let mut messages = vec![json!({ "role": "user", "content": "hi" })];
        state.lock().unwrap().turn_active = true;
        local::stream_turn(
            &base_url,
            model,
            PAIR_SYSTEM_PROMPT,
            &mut messages,
            &state,
            &turn_tx,
        );
        if let Some(h) = server {
            h.join().unwrap();
        }
        let end = turn_rx.try_recv().expect("turn ended");
        assert!(end.is_error, "{label}: expected error, got: {}", end.text);
        assert!(
            end.text.contains(expected_needle),
            "{label}: expected {expected_needle:?} in {:?}",
            end.text
        );
        assert!(
            !state.lock().unwrap().turn_active(),
            "{label}: turn_active must clear"
        );
        assert!(
            messages.is_empty(),
            "{label}: unanswered user message must be popped"
        );
    }

    stop.store(true, Ordering::Relaxed);
    pump.join().unwrap();
}

/// The wall-clock ceiling cuts both non-newline trickling streams and silent
/// bodies promptly at the deadline, balances the conversation, and closes the
/// underlying socket so the peer observes EOF immediately instead of leaking
/// connections until the socket timeout.
#[test]
fn stream_turn_deadline_cuts_trickling_and_silent_bodies_and_releases_socket() {
    let harness = OwnerHarness::start("hello world");
    let (state, stop, pump) = pumped_state(&harness);
    let (turn_tx, turn_rx) = std::sync::mpsc::channel();

    // Case 1: non-newline trickling stream cut per-chunk at deadline.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let stop_trickle = Arc::new(AtomicBool::new(false));
    let server = {
        let stop_trickle = Arc::clone(&stop_trickle);
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = [0u8; 4096];
            let _ = sock.read(&mut req);
            let _ = sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n");
            while !stop_trickle.load(Ordering::Relaxed) {
                if sock.write_all(b".").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };
    let mut messages = vec![json!({ "role": "user", "content": "hi" })];
    state.lock().unwrap().turn_active = true;
    let started = Instant::now();
    local::stream_turn_until(
        &base_url,
        "test-model",
        PAIR_SYSTEM_PROMPT,
        &mut messages,
        &state,
        &turn_tx,
        Instant::now() + Duration::from_millis(300),
    );
    let elapsed = started.elapsed();
    stop_trickle.store(true, Ordering::Relaxed);
    let _ = server.join();
    let end = turn_rx.try_recv().expect("trickle turn ended");
    assert!(end.is_error, "a deadline cut is a failure: {}", end.text);
    assert!(
        elapsed < Duration::from_secs(3),
        "trickle cut took {elapsed:?}"
    );
    assert!(messages.is_empty());

    // Case 2: completely silent stream body cut at deadline AND socket released (EOF).
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let (eof_tx, eof_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut req = [0u8; 4096];
        let _ = sock.read(&mut req);
        let _ = sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n");
        let mut probe = [0u8; 64];
        loop {
            match sock.read(&mut probe) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        let _ = eof_tx.send(());
    });
    let mut messages = vec![json!({ "role": "user", "content": "hi" })];
    state.lock().unwrap().turn_active = true;
    let started = Instant::now();
    local::stream_turn_until(
        &base_url,
        "test-model",
        PAIR_SYSTEM_PROMPT,
        &mut messages,
        &state,
        &turn_tx,
        Instant::now() + Duration::from_millis(300),
    );
    let elapsed = started.elapsed();
    let end = turn_rx.try_recv().expect("silent turn ended");
    assert!(
        end.is_error,
        "a silent deadline cut is a failure: {}",
        end.text
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "silent body cut took {elapsed:?}"
    );
    eof_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the deadline cut must close the connection, not park it until the socket timeout");
    assert!(messages.is_empty());

    stop.store(true, Ordering::Relaxed);
    pump.join().unwrap();
}

/// An endpoint with no `/v1/messages` route (FastFlowLM) is switched to the
/// OpenAI wire on the spot: the 404 is probed once, the fenced edit streams
/// through `/v1/chat/completions`, and the next turn skips the probe.
#[test]
fn an_openai_only_endpoint_is_reached_through_chat_completions() {
    let harness = OwnerHarness::start("hello world");
    let (state, stop, pump) = pumped_state(&harness);
    let (base_url, paths, server) = serve_openai_only(
        &["«EDIT demo.txt:0:6-0:11", "»\n", "openai", "\n«END»\n"],
        3,
    );
    let (turn_tx, turn_rx) = std::sync::mpsc::channel();
    let mut messages = vec![json!({ "role": "user", "content": "fix demo.txt" })];
    local::stream_turn(
        &base_url,
        "test-model",
        PAIR_SYSTEM_PROMPT,
        &mut messages,
        &state,
        &turn_tx,
    );
    harness.wait_until("the OpenAI-wire edit to converge", |h| {
        h.doc().as_deref() == Some("hello openai")
    });
    let end = turn_rx.try_recv().expect("turn ended");
    assert!(!end.is_error, "{}", end.text);
    assert_eq!(messages.len(), 2, "assistant reply appended");
    // A second turn goes straight to the OpenAI route.
    messages.push(json!({ "role": "user", "content": "again" }));
    local::stream_turn(
        &base_url,
        "test-model",
        PAIR_SYSTEM_PROMPT,
        &mut messages,
        &state,
        &turn_tx,
    );
    server.join().unwrap();
    assert_eq!(
        *paths.lock().unwrap(),
        [
            "/v1/messages",
            "/v1/chat/completions",
            "/v1/chat/completions"
        ]
    );
    stop.store(true, Ordering::Relaxed);
    pump.join().unwrap();
}

/// The childless local seat end to end: seat_local connects the guest
/// seat, the queued turn streams the stub endpoint's fenced edit into
/// the owner's replica, the turn ends cleanly, and shutdown returns
/// promptly (no child, no grace-kill).
#[test]
fn seat_local_drives_a_turn_end_to_end() {
    let harness = OwnerHarness::start("hello world");
    let (base_url, server) = serve_sse_once(&[
        "Let me fix that.\n",
        "«EDIT demo.txt:0:6-0:11",
        "»\n",
        "streamed",
        " edit",
        "\n«END»\nDone.\n",
    ]);
    let pilot = seat_local(
        &harness.socket,
        None,
        "pilot",
        &base_url,
        None,
        "test-model",
        None,
    )
    .unwrap();
    assert!(!pilot.reader_finished(), "a local seat never loses a child");

    send_turn(&pilot.state, &pilot.sink, "fix demo.txt").unwrap();
    let end = pilot
        .turn_rx
        .recv_timeout(Duration::from_secs(60))
        .expect("turn ends");
    assert!(!end.is_error && !end.cancelled, "{}", end.text);
    server.join().unwrap();

    harness.wait_until("the streamed edit to converge", |h| {
        h.doc().as_deref() == Some("hello streamed edit")
    });
    harness.wait_until("stream-state inactive", |h| {
        h.stream_states().contains(&("pilot".to_string(), false))
    });

    let start = Instant::now();
    pilot.shutdown();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "local shutdown must not block on a grace-kill"
    );
}

/// PairHost::spawn dispatches on the provider: a Local config refuses to
/// seat without a model (there is no CLI default to fall back to), and
/// with one it seats childless, names the model in its badge title, and
/// drives a whole-line ask turn from the endpoint into the owner's replica.
#[test]
fn pair_host_spawns_local_backend_without_a_child() {
    let harness = OwnerHarness::start("hello world");
    let no_model = PairConfig {
        socket: harness.socket.clone(),
        workspace: harness._dir.path().to_path_buf(),
        name: String::from("claude"),
        model: None,
        task: None,
        provider: Provider::Local {
            base_url: String::from("http://127.0.0.1:9"),
            context: None,
        },
    };
    let err = match crate::pair_host::PairHost::spawn(no_model) {
        Err(e) => e,
        Ok(_) => panic!("a local provider without a model must refuse to seat"),
    };
    assert!(
        err.to_string().contains("--model"),
        "the refusal must hint at --model: {err}"
    );

    let (base_url, server) =
        serve_sse_once(&["«EDIT demo.txt:0-0", "»\nhello streamed edit\n", "«END»\n"]);
    let mut host = crate::pair_host::PairHost::spawn(PairConfig {
        socket: harness.socket.clone(),
        workspace: harness._dir.path().to_path_buf(),
        name: String::from("claude"),
        model: Some(String::from("test-model")),
        task: None,
        provider: Provider::Local {
            base_url,
            context: None,
        },
    })
    .unwrap();
    assert_eq!(host.title(), "claude (test-model)");
    assert!(!host.is_busy());
    host.send_ask_turn("demo.txt", (0, 0), "", "rewrite line 0", "hello world")
        .unwrap();
    server.join().unwrap();
    harness.wait_until("the whole-line edit to converge", |h| {
        h.doc().as_deref() == Some("hello streamed edit")
    });
    harness.wait_until("the turn to end", |_| {
        host.poll().iter().any(|e| {
            matches!(
                e,
                crate::pair::PairEvent::TurnDone {
                    cancelled: false,
                    failed: None
                }
            )
        })
    });
}

// ---------------------------------------------------------------------------
// PairState staging, rollbacks, carets, and regions
// ---------------------------------------------------------------------------

/// Turn staging, deferred/parked/nested rollbacks, dead-sink send recovery,
/// and unsolicited `result` filtering preserve turn books across failures.
#[test]
fn turn_staging_rollbacks_and_unsolicited_results() {
    let harness = OwnerHarness::start("hello");

    // Stale rollback never stomps a newer staged turn.
    {
        let session = connect_session(&harness.socket, "pilot").unwrap();
        let state = Mutex::new(PairState::new(session, None));
        let mut st = state.lock().unwrap();
        let staged_a = st.stage_turn("demo.txt", "one", false);
        let _staged_b = st.stage_turn("demo.txt", "two", true);
        st.unstage_turn(staged_a);
        assert_eq!(st.last_seen_of("demo.txt").as_deref(), Some("two"));
        assert!(st.comment_only);
    }

    // Parked rollback blocks while contended, applies and clears once free.
    {
        let session = connect_session(&harness.socket, "pilot").unwrap();
        let state = Mutex::new(PairState::new(session, None));
        let staged = state.lock().unwrap().stage_turn("demo.txt", "one", false);
        let parked = Mutex::new(Some(staged));
        assert!(!crate::pair_host::drain_parked(&parked, || None));
        assert!(parked.lock().unwrap().is_some());
        assert!(crate::pair_host::drain_parked(&parked, || Some(
            state.lock().unwrap()
        )));
        assert!(parked.lock().unwrap().is_none());
        assert_eq!(state.lock().unwrap().last_seen_of("demo.txt"), None);
    }

    // Nested rollbacks applied newest-first unwind all the way to original state.
    {
        let session = connect_session(&harness.socket, "pilot").unwrap();
        let state = Mutex::new(PairState::new(session, None));
        let mut st = state.lock().unwrap();
        let staged_a = st.stage_turn("demo.txt", "one", false);
        let staged_b = st.stage_turn("demo.txt", "two", true);
        st.unstage_turn(staged_b);
        st.unstage_turn(staged_a);
        assert_eq!(st.last_seen_of("demo.txt"), None);
        assert!(!st.comment_only);
        assert_eq!(st.target_file, None);
    }

    // Failed write to a dead stdin unlatches turn_active and preserves pending_note.
    {
        let (state, stop, pump) = pumped_state(&harness);
        state.lock().unwrap().pending_note = Some(String::from("cancelled: f.rs"));
        let dead = TurnSink::Claude(Arc::new(Mutex::new(None)));
        let err = write_user_turn(&state, &dead, String::from("hi"))
            .expect_err("a dead stdin must fail the send");
        assert!(err.to_string().contains("stdin"), "{err}");
        {
            let st = state.lock().unwrap();
            assert!(
                !st.turn_active,
                "a turn that never left must not stay active"
            );
            assert_eq!(st.pending_note.as_deref(), Some("cancelled: f.rs"));
        }
        stop.store(true, Ordering::Relaxed);
        pump.join().unwrap();
    }

    // Genuine result ends an active turn once; unsolicited duplicate does not
    // queue a phantom TurnEnd or clear a newer turn's comment-only staging.
    {
        let session = connect_session(&harness.socket, "pilot").unwrap();
        let state = Mutex::new(PairState::new(session, None));
        let mut fence = FenceMachine::new();
        let (turn_tx, turn_rx) = std::sync::mpsc::channel();
        let result = json!({ "type": "result", "is_error": false, "result": "done" });

        state.lock().unwrap().turn_active = true;
        handle_claude_event(&state, &mut fence, &result, &turn_tx);
        assert!(turn_rx.try_recv().is_ok(), "genuine result ends the turn");

        state.lock().unwrap().stage_turn("demo.txt", "one", true);
        handle_claude_event(&state, &mut fence, &result, &turn_tx);
        assert!(turn_rx.try_recv().is_err(), "duplicate result ends no turn");
        assert!(state.lock().unwrap().comment_only);
    }
}

/// Persistent AI caret: opening an edit region supersedes an unresolved pending
/// park; otherwise a pre-bootstrap park broadcasts once live, out-of-range parks
/// clamp to EOF, and landed NOTE fences park the caret at their anchor row.
#[test]
fn caret_parking_bootstrap_notes_and_edit_supersession() {
    let harness = OwnerHarness::start("l0\nl1\nl2\nl3");

    // Opening a region before the pump resolves pending_caret supersedes it.
    {
        let session = connect_session(&harness.socket, "pilot").unwrap();
        let state = Mutex::new(PairState::new(session, None));
        {
            let mut st = state.lock().unwrap();
            st.begin_turn("demo.txt", "l0\nl1\nl2\nl3", false);
            st.park_caret("demo.txt", 1);
            assert!(st.pending_caret.is_some(), "not live yet: the park waits");
        }
        wait_live(&state, "demo.txt");
        let mut st = state.lock().unwrap();
        open_region(&mut st, "demo.txt", (0, 0), (0, 0));
        assert!(
            st.pending_caret.is_none(),
            "the edit's caret supersedes the pending park"
        );
    }

    // With pump: pre-bootstrap park resolves on row 1, out-of-range clamps to
    // row 3, and a landed NOTE fence parks at row 2.
    let (state, stop, pump) = pumped_state(&harness);
    {
        let mut st = state.lock().unwrap();
        st.begin_turn("demo.txt", "l0\nl1\nl2\nl3", false);
        st.park_caret("demo.txt", 1);
    }
    harness.wait_until("the parked caret to broadcast", |h| {
        h.carets()
            .iter()
            .any(|(n, r, c)| n == "pilot" && *r == 1 && *c == 0)
    });
    state.lock().unwrap().park_caret("demo.txt", 99);
    harness.wait_until("the clamped caret", |h| {
        h.carets().iter().any(|(n, r, _)| n == "pilot" && *r == 3)
    });
    apply_fence_event(
        &state,
        FenceEvent::NoteStart {
            file: "demo.txt".into(),
            row: 2,
        },
    );
    apply_fence_event(&state, FenceEvent::NoteBody("look here".into()));
    apply_fence_event(&state, FenceEvent::NoteEnd);
    harness.wait_until("the note's caret", |h| {
        h.carets().iter().any(|(n, r, _)| n == "pilot" && *r == 2)
    });
    stop.store(true, Ordering::Relaxed);
    let _ = pump.join();
}

/// Ask and reply turns park the navigator's caret at their focus row
/// (the invoked range start / the answered note's row), so the caret is
/// visible from the first interaction even on comment-only turns.
#[test]
fn ask_and_reply_turns_park_the_navigator_caret() {
    let harness = OwnerHarness::start("l0\nl1\nl2");
    let mut cmd = Command::new("cat");
    cmd.stdin(Stdio::piped());
    let asker = crate::pair_host::PairHost::spawn_cmd(&harness.socket, "asker", None, cmd).unwrap();
    asker
        .send_ask_turn("demo.txt", (1, 1), "", "look at this", "l0\nl1\nl2")
        .unwrap();
    harness.wait_until("the ask turn's caret", |h| {
        h.carets().iter().any(|(n, r, _)| n == "asker" && *r == 1)
    });
    // The caret reaching the owner and the seat recording its site id
    // are two arrivals, not one (#338).
    harness.wait_until("the seat's per-file site ids (its wire identity)", |_| {
        !asker.caret_sites().is_empty()
    });

    let mut cmd = Command::new("cat");
    cmd.stdin(Stdio::piped());
    let replier =
        crate::pair_host::PairHost::spawn_cmd(&harness.socket, "replier", None, cmd).unwrap();
    replier
        .send_reply_turn("demo.txt", 2, "seed note", "why here?", "l0\nl1\nl2")
        .unwrap();
    harness.wait_until("the reply turn's caret", |h| {
        h.carets().iter().any(|(n, r, _)| n == "replier" && *r == 2)
    });
}

#[test]
fn a_note_inside_an_edited_block_keeps_its_row() {
    let text = "a\nb\nc\nd\ne";
    let harness = OwnerHarness::start(text);
    let (state, stop, pump) = pumped_state(&harness);
    {
        let mut st = state.lock().unwrap();
        st.begin_turn("demo.txt", text, false);
        // On "c" (row 2), inside rows 1..=3.
        let id = st.take_note_id();
        st.notes.push(Note {
            id,
            file: String::from("demo.txt"),
            offset: 4,
            body: String::from("remark"),
        });
    }
    apply_fence_event(
        &state,
        FenceEvent::EditStart {
            file: String::from("demo.txt"),
            start: (1, 0),
            end: (3, 1),
        },
    );
    apply_fence_event(&state, FenceEvent::EditBody(String::from("B\nC\nD\nX\nY")));
    apply_fence_event(&state, FenceEvent::EditEnd);
    let (row, short) = {
        let st = state.lock().unwrap();
        let lines = st.doc_lines("demo.txt").unwrap();
        let n = &st.notes[0];
        (position(&lines, n.offset).0, lines.len())
    };
    // New text "a B C D X Y e": the note was the block's second row (index 1
    // of "b c d"), so it sits on "C" (row 2), not past the block on "e".
    assert_eq!((row, short), (2, 7));
    stop.store(true, Ordering::Relaxed);
    pump.join().unwrap();
}

/// A note offset left inside a multi-byte character (kept across a rebootstrap)
/// must not make the edit's note placement slice the text and panic.
#[test]
fn a_note_offset_inside_a_multibyte_character_survives_an_edit() {
    let text = "aéx";
    let harness = OwnerHarness::start(text);
    let (state, stop, pump) = pumped_state(&harness);
    {
        let mut st = state.lock().unwrap();
        st.begin_turn("demo.txt", text, false);
        let id = st.take_note_id();
        st.notes.push(Note {
            id,
            file: String::from("demo.txt"),
            offset: 2, // inside "é" (bytes 1..3)
            body: String::from("remark"),
        });
    }
    apply_fence_event(
        &state,
        FenceEvent::EditStart {
            file: String::from("demo.txt"),
            start: (0, 0),
            end: (0, 3),
        },
    );
    apply_fence_event(&state, FenceEvent::EditBody(String::from("new")));
    apply_fence_event(&state, FenceEvent::EditEnd);
    assert!(state.lock().is_ok(), "the state mutex is not poisoned");
    stop.store(true, Ordering::Relaxed);
    pump.join().unwrap();
}

/// Region edge cases: an inverted whole-line range discards the edit via the
/// Navigator OUTPUT channel (not stderr) without mutating the doc, and
/// aborting a streamed edit un-shifts every note anchor (below, at, and inside
/// the edited span) back to its pre-edit offset.
#[test]
fn region_edge_cases_inverted_range_and_aborted_note_unshift() {
    // Inverted range drop via OUTPUT channel.
    {
        let harness = OwnerHarness::start("l0\nl1\nl2\nl3\nl4\nl5");
        let session = connect_session(&harness.socket, "pilot").unwrap();
        let state = Mutex::new(PairState::new(session, None));
        state
            .lock()
            .unwrap()
            .begin_turn("demo.txt", "l0\nl1\nl2\nl3\nl4\nl5", false);
        wait_live(&state, "demo.txt");
        let baseline = crate::output::snapshot("Navigator")
            .unwrap_or_default()
            .len();
        let mut st = state.lock().unwrap();
        open_region(&mut st, "demo.txt", (4, 0), (2, usize::MAX));
        assert!(st.discarding, "the inverted edit's body must be discarded");
        assert_eq!(
            st.session.doc_text("demo.txt"),
            Some("l0\nl1\nl2\nl3\nl4\nl5")
        );
        let lines = crate::output::snapshot("Navigator").unwrap_or_default();
        assert!(
            lines
                .iter()
                .skip(baseline)
                .any(|l| l.text.contains("inverted")),
            "the drop is reported on the OUTPUT channel"
        );
    }

    // Aborting a streamed edit restores notes below, at, and inside [0, 5).
    {
        let harness = OwnerHarness::start("hello world");
        let (state, stop, pump) = pumped_state(&harness);
        {
            let mut st = state.lock().unwrap();
            st.begin_turn("demo.txt", "hello world", false);
            for offset in [8usize, 0, 2] {
                let id = st.take_note_id();
                st.notes.push(Note {
                    id,
                    file: String::from("demo.txt"),
                    offset,
                    body: String::from("remark"),
                });
            }
        }
        apply_fence_event(
            &state,
            FenceEvent::EditStart {
                file: String::from("demo.txt"),
                start: (0, 0),
                end: (0, 5),
            },
        );
        apply_fence_event(
            &state,
            FenceEvent::EditBody(String::from("hi there friend")),
        );
        apply_fence_event(&state, FenceEvent::EditAbort);
        let offsets: Vec<usize> = state
            .lock()
            .unwrap()
            .notes
            .iter()
            .map(|n| n.offset)
            .collect();
        assert_eq!(
            offsets,
            [8, 0, 2],
            "the revert must restore every note anchor the edit had moved"
        );
        stop.store(true, Ordering::Relaxed);
        pump.join().unwrap();
    }
}

// ---------------------------------------------------------------------------
// PairHost & Pilot concurrency, teardown, and end-to-end regressions
// ---------------------------------------------------------------------------

/// The UI thread must NEVER wait on the pilot's state mutex: pilot
/// threads hold it across blocking relay writes (write_frame_blocking
/// spins on WouldBlock with no deadline), and the App draining the
/// relay is what completes those writes — so a blocking read from the
/// render/tick path closes a circular wait and hangs the editor. Every
/// UI-facing host method answers from a fallback when the mutex is
/// contended.
#[test]
fn ui_reads_answer_instantly_while_the_pilot_mutex_is_held() {
    let harness = OwnerHarness::start("hello world");
    let host = crate::pair_host::PairHost::spawn(PairConfig {
        socket: harness.socket.clone(),
        workspace: harness._dir.path().to_path_buf(),
        name: String::from("nav"),
        model: Some(String::from("m")),
        task: None,
        provider: Provider::Local {
            base_url: String::from("http://127.0.0.1:9"),
            context: None,
        },
    })
    .unwrap();
    let state = host.state_for_tests().expect("pilot state");
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _guard = state.lock().unwrap();
        locked_tx.send(()).unwrap();
        let _ = release_rx.recv();
    });
    locked_rx.recv().unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let busy = host.is_busy();
        let _ = host.caret_sites();
        let _ = host.notes_snapshot("demo.txt");
        let seen = host.last_seen("demo.txt");
        let rejected = host.send_yield_turn("demo.txt", "x").is_err();
        done_tx.send((busy, seen, rejected)).unwrap();
        drop(host);
    });
    let (busy, seen, rejected) = done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("UI reads must answer instantly while the pilot mutex is held");
    assert!(busy, "contended = the pilot is mid-work = busy");
    assert_eq!(seen, None, "no baseline is better than a blocked frame");
    assert!(rejected, "a send under contention reports mid-turn");
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    reader.join().unwrap();
}

/// is_busy() must stay true from the send until the App CONSUMES the
/// turn's end: the reader clears turn_active before it queues TurnEnd,
/// so a tick landing in that window saw an idle seat and started a new
/// turn that stole the finished turn's origin and counters.
#[test]
fn the_seat_stays_busy_until_turn_done_is_consumed() {
    if !is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let harness = OwnerHarness::start("hello world");
    let (cmd, _) = fake_claude_cmd(&harness, "stream");
    let mut host =
        crate::pair_host::PairHost::spawn_cmd(&harness.socket, "nav", None, cmd).unwrap();
    host.send_yield_turn("demo.txt", "hello world").unwrap();
    let state = host.state_for_tests().expect("pilot state");
    let deadline = Instant::now() + Duration::from_secs(60);
    while state.lock().unwrap().turn_active() {
        assert!(Instant::now() < deadline, "the fake turn never finished");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        host.is_busy(),
        "the turn's end has not been consumed yet: the seat is still busy"
    );
    let refused = host
        .send_yield_turn("demo.txt", "hello world")
        .expect_err("a send in the finish window must be refused");
    assert!(
        refused.to_string().contains("mid-turn"),
        "the refusal names the reason: {refused}"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if host
            .poll()
            .iter()
            .any(|e| matches!(e, crate::pair::PairEvent::TurnDone { .. }))
        {
            break;
        }
        assert!(Instant::now() < deadline, "TurnDone never arrived");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !settle(&false, || host.is_busy()),
        "consumed: the seat is idle again"
    );
    drop(host);
    // External selection turns must arm the same pending gate until poll()
    // consumes TurnDone so a subsequent workspace turn cannot steal its origin.
    let (cmd, _) = fake_claude_cmd(&harness, "stream");
    let mut host =
        crate::pair_host::PairHost::spawn_cmd(&harness.socket, "nav", None, cmd).unwrap();
    let state = host.state_for_tests().expect("pilot state");
    host.send_external_selection_turn("/usr/include/x.h", (0, 0), "explain", "hello world")
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while state.lock().unwrap().turn_active() {
        assert!(
            Instant::now() < deadline,
            "the external turn never finished"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        host.is_busy(),
        "external turn must stay busy until poll() consumes TurnDone"
    );
    assert!(
        host.send_yield_turn("demo.txt", "hello world").is_err(),
        "a workspace turn must be refused before external TurnDone is consumed"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if host
            .poll()
            .iter()
            .any(|e| matches!(e, crate::pair::PairEvent::TurnDone { .. }))
        {
            break;
        }
        assert!(Instant::now() < deadline, "external TurnDone never arrived");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!settle(&false, || host.is_busy()), "external turn consumed");
    drop(host);
}

/// A turn cannot be sent while one is still streaming: the host rejects
/// the overlapping turn (before begin_turn runs) so the shared
/// comment-only flag is never clobbered mid-stream.
#[test]
fn a_turn_is_rejected_while_another_is_streaming() {
    if !is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let harness = OwnerHarness::start("line zero\nline one");
    let (cmd, _) = fake_claude_cmd(&harness, "hang");
    let host = crate::pair_host::PairHost::spawn_cmd(&harness.socket, "nav", None, cmd).unwrap();

    host.send_ask_turn("demo.txt", (0, 0), "", "do a thing", "line zero\nline one")
        .unwrap();
    assert!(host.is_busy(), "the ask turn is streaming");

    let err = host
        .send_yield_turn("demo.txt", "line zero\nline one")
        .unwrap_err();
    assert!(
        err.to_string().contains("mid-turn"),
        "expected a mid-turn rejection, got: {err}"
    );
    assert!(host.is_busy(), "the original ask turn is untouched");
    drop(host);
}

/// A yield whose send failed must not keep the look: last_seen is the
/// diff baseline (a retry would diff the file against itself and show
/// the model nothing), and the latched comment_only would silently
/// edit-suppress the next successful turn.
#[test]
fn a_failed_yield_leaves_no_look_behind() {
    if !is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let harness = OwnerHarness::start("hello world");
    // Close stdin BEFORE stdout so stdout's EOF (Died) guarantees stdin's
    // read end is already gone; sleep keeps the pid alive for grace-kill.
    let mut cmd = Command::new("python3");
    cmd.arg("-c")
        .arg("import os,time; os.close(0); os.close(1); time.sleep(60)");
    let mut host =
        crate::pair_host::PairHost::spawn_cmd(&harness.socket, "nav", None, cmd).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if host
            .poll()
            .iter()
            .any(|e| matches!(e, crate::pair::PairEvent::Died(_)))
        {
            break;
        }
        assert!(Instant::now() < deadline, "the child never died");
        std::thread::sleep(Duration::from_millis(10));
    }
    let err = host.send_yield_turn("demo.txt", "hello world").unwrap_err();
    assert!(
        format!("{err:#}").contains("claude"),
        "the send must fail at the claude sink, not before staging: {err:#}"
    );
    assert_eq!(
        host.last_seen("demo.txt"),
        None,
        "a failed yield keeps no baseline"
    );
    assert!(
        !settle(&false, || host.is_busy()),
        "a failed yield keeps no busy latch"
    );
    drop(host);
}

/// Dropping a host with a lingering child must return immediately (never block
/// the UI thread on the 2s grace-kill), and `join_teardowns()` must wait for
/// the detached teardown to reap the child (#2725).
#[test]
fn drop_detaches_grace_kill_and_join_teardowns_reaps_child() {
    if !is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let harness = OwnerHarness::start("hello world");
    let mut cmd = std::process::Command::new("python3");
    cmd.arg("-c").arg("import time; time.sleep(120)");
    let host = crate::pair_host::PairHost::spawn_cmd(&harness.socket, "nav", None, cmd).unwrap();
    let pid = host
        .child_id_for_tests()
        .expect("a claude seat has a child") as libc::pid_t;
    // SAFETY: signal 0 only checks that `pid` exists; nothing is sent.
    let exists = |pid| unsafe { libc::kill(pid, 0) } == 0;
    assert!(exists(pid), "the sleeper child must be running");

    // Simulate a worker stuck inside a relay write. A blocking teardown
    // would wait for the entire timeout before it could release the pilot.
    let state = host.state_for_tests().unwrap();
    let (held, locked) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        let _guard = state.lock().unwrap();
        held.send(()).unwrap();
        let _ = resume.recv_timeout(Duration::from_secs(5));
    });
    locked.recv_timeout(Duration::from_secs(5)).unwrap();
    let t = Instant::now();
    drop(host);
    assert!(crate::pair_host::retiring(&harness.socket));
    release.send(()).unwrap();
    writer.join().unwrap();
    assert!(
        t.elapsed() < Duration::from_secs(1),
        "Drop blocked on the grace-kill for {:?}; teardown must be detached",
        t.elapsed()
    );
    crate::pair_host::join_teardowns();
    assert!(!crate::pair_host::retiring(&harness.socket));
    assert!(
        !exists(pid),
        "after join_teardowns the dropped host's child must be reaped"
    );
}

/// End to end: the fake claude's fenced edit streams through the pilot
/// into the owner's replica as MULTIPLE ops (token streaming, not one
/// bulk insert), bracketed by StreamState active/inactive.
#[test]
fn pilot_streams_a_fenced_edit_into_the_owner() {
    if !is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let harness = OwnerHarness::start("hello world");
    let (pilot, _) = spawn_pilot(&harness, "stream");

    harness.wait_until("the streamed edit to converge", |h| {
        h.doc().as_deref() == Some("hello streamed edit")
    });
    harness.wait_until("stream-state inactive", |h| {
        h.stream_states().contains(&("pilot".to_string(), false))
    });
    assert!(
        harness
            .stream_states()
            .contains(&("pilot".to_string(), true)),
        "owner saw the stream start"
    );
    assert!(
        harness.remote_edit_count() >= 3,
        "the edit must arrive as multiple streamed ops, got {}",
        harness.remote_edit_count()
    );
    pilot.join().unwrap().expect("pilot exits cleanly");
}

/// A claude child that never exits on stdin EOF (the real CLI's MCP
/// teardown can linger) must not hang the pilot's exit: cleanup kills
/// it after a short grace instead of joining the reader forever.
#[test]
fn pilot_exit_does_not_hang_on_a_lingering_claude() {
    if !is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let harness = OwnerHarness::start("hello world");
    let (pilot, _) = spawn_pilot(&harness, "linger");
    harness.wait_until("the streamed edit to converge", |h| {
        h.doc().as_deref() == Some("hello streamed edit")
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    while !pilot.is_finished() {
        assert!(
            Instant::now() < deadline,
            "pilot exit hung on the lingering claude child"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    pilot.join().unwrap().expect("pilot exits cleanly");
}

/// Cancel mid-stream: the owner broadcasts StreamCancel while the fake
/// claude is blocked mid-body; the pilot reverts the streamed text,
/// writes a control_request interrupt to claude's stdin, and drops the
/// post-cancel deltas. The conversation still ends its turn cleanly.
#[test]
fn pilot_cancel_reverts_and_interrupts() {
    if !is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let harness = OwnerHarness::start("hello world");
    let (pilot, log) = spawn_pilot(&harness, "cancel");

    harness.wait_until("the partial body to converge", |h| {
        h.doc().is_some_and(|d| d.contains("streamed"))
    });
    harness.owner.lock().unwrap().send_stream_cancel();

    harness.wait_until("the revert to converge", |h| {
        h.doc().as_deref() == Some("hello world")
    });
    pilot.join().unwrap().expect("pilot exits cleanly");

    assert_eq!(
        harness.doc().as_deref(),
        Some("hello world"),
        "post-cancel deltas must never land"
    );
    harness.wait_until("stream-state inactive", |h| {
        h.stream_states().contains(&("pilot".to_string(), false))
    });
    let log_text = std::fs::read_to_string(&log).unwrap();
    assert!(
        log_text.contains("control_request") && log_text.contains("interrupt"),
        "the interrupt must land on claude's stdin: {log_text:?}"
    );
}

/// In-process PairHost note lifecycle: badge title uses the bare name on the
/// claude backend, NOTE fences emit `NoteAdded` and snapshot by row with id 1,
/// manual `add_note`/`append_to_note`/`remove_note` keep stable distinct ids,
/// and open note boxes survive a follow-up turn on the same file.
#[test]
fn pair_host_note_lifecycle_fenced_manual_and_across_turns() {
    if !is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let harness = OwnerHarness::start("hello world\nsecond line");
    let (cmd, _) = fake_claude_cmd(&harness, "notes");
    let mut host =
        crate::pair_host::PairHost::spawn_cmd(&harness.socket, "navigator", None, cmd).unwrap();
    assert_eq!(host.title(), "navigator");
    host.send_task("@demo.txt look this over").unwrap();

    // Wait until both TurnDone and NoteAdded land (poll drains events first).
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut events: Vec<crate::pair::PairEvent> = Vec::new();
    while !(events
        .iter()
        .any(|e| matches!(e, crate::pair::PairEvent::TurnDone { .. }))
        && events
            .iter()
            .any(|e| matches!(e, crate::pair::PairEvent::NoteAdded { .. })))
    {
        assert!(
            Instant::now() < deadline,
            "no TurnDone + NoteAdded; saw {events:?}"
        );
        events.extend(host.poll());
        std::thread::sleep(Duration::from_millis(10));
    }
    let note = events
        .iter()
        .find_map(|e| match e {
            crate::pair::PairEvent::NoteAdded {
                file, row, body, ..
            } => Some((file.clone(), *row, body.clone())),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no NoteAdded; saw {events:?}"));
    assert_eq!(note.0, "demo.txt");
    assert_eq!(note.1, 1, "anchored to the fenced row");
    assert!(note.2.contains("second line could be tighter"));
    let first = (1, 1, "second line could be tighter".to_string());
    let expected = vec![first.clone()];
    assert_eq!(
        settle(&expected, || host.notes_snapshot("demo.txt")),
        expected,
        "(id, row, body): the first note of the seat gets id 1"
    );

    // Manual box mutations: distinct ids, append, selective remove.
    let id_a = host
        .add_note("demo.txt", 0, "turn summary")
        .expect("demo.txt is served by the owner");
    let id_b = host.add_note("demo.txt", 1, "second thought").unwrap();
    assert_ne!(id_a, id_b, "every note gets its own id");
    let expected = vec![
        first.clone(),
        (id_a, 0, "turn summary".to_string()),
        (id_b, 1, "second thought".to_string()),
    ];
    assert_eq!(
        settle(&expected, || host.notes_snapshot("demo.txt")),
        expected
    );

    assert!(host.append_to_note(id_a, "you: tell me more"));
    assert!(
        !host.append_to_note(9999, "to a box that is gone"),
        "a missing note reports the failed write"
    );
    let expected = vec![
        first.clone(),
        (id_a, 0, "turn summary\nyou: tell me more".to_string()),
        (id_b, 1, "second thought".to_string()),
    ];
    assert_eq!(
        settle(&expected, || host.notes_snapshot("demo.txt")),
        expected
    );

    host.remove_note(id_a);
    let surviving = vec![first, (id_b, 1, "second thought".to_string())];
    assert_eq!(
        settle(&surviving, || host.notes_snapshot("demo.txt")),
        surviving,
        "only the ignored note is gone"
    );

    // A follow-up turn on the same file must not wipe surviving boxes.
    host.send_yield_turn("demo.txt", "hello world\nsecond line")
        .unwrap();
    assert_eq!(
        settle(&surviving, || host.notes_snapshot("demo.txt")),
        surviving,
        "open boxes survive the next turn"
    );
    drop(host);
}

/// Host-enforced comment-only: the scripted claude streams an EDIT fence
/// during a yielded turn; the owner's buffer must stay byte-identical
/// and the suppression and stderr chatter must route to OUTPUT, not Commentary.
#[test]
fn yield_turn_suppresses_edits() {
    if !is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let harness = OwnerHarness::start("hello world");
    let (cmd, _) = fake_claude_cmd(&harness, "stream");
    let mut host =
        crate::pair_host::PairHost::spawn_cmd(&harness.socket, "navigator", None, cmd).unwrap();
    host.send_yield_turn("demo.txt", "hello world").unwrap();
    let events = wait_turn_done(&mut host);

    assert_eq!(harness.remote_edit_count(), 0, "edit must be suppressed");
    assert!(
        !events.iter().any(|e| matches!(
            e,
            crate::pair::PairEvent::Commentary(c)
                if c.contains("suppressed") || c.contains("[claude]")
        )),
        "diagnostics must not become comment boxes; saw {events:?}"
    );
    // Whole-snapshot search: OUTPUT is a shared evicting ring.
    let wait_output = |needle: &str| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let lines = crate::output::snapshot("Navigator").unwrap_or_default();
            if lines.iter().any(|l| l.text.contains(needle)) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "OUTPUT never carried {needle:?}: {lines:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait_output("suppressed");
    wait_output("[claude] mcp server starting");
    drop(host);
}

/// #1382: the owner renames the file the navigator is streaming a
/// replacement into. The rest of the stream lands in it under its new name,
/// and an abort still puts the original text back, instead of both looking
/// for the old path, finding no document, and leaving half a replacement.
#[test]
fn a_stream_follows_its_file_when_the_owner_renames_it() {
    let harness = OwnerHarness::start("hello world");
    let (state, stop, pump) = pumped_state(&harness);
    let renamed = |h: &OwnerHarness| {
        h.owner
            .lock()
            .unwrap()
            .doc_text("renamed.txt")
            .map(str::to_string)
    };

    apply_fence_event(
        &state,
        FenceEvent::EditStart {
            file: String::from("demo.txt"),
            start: (0, 6),
            end: (0, 11),
        },
    );
    apply_fence_event(&state, FenceEvent::EditBody(String::from("stream")));
    harness.wait_until("the first chunk to land", |h| {
        h.doc().as_deref() == Some("hello stream")
    });

    harness
        .owner
        .lock()
        .unwrap()
        .rename_path("demo.txt", "renamed.txt");
    harness.wait_until("the navigator to hear of the rename", |_| {
        state.lock().unwrap().session.is_live("renamed.txt")
    });
    apply_fence_event(&state, FenceEvent::EditBody(String::from("ed edit")));
    harness.wait_until("the rest of the stream to land in the renamed file", |h| {
        renamed(h).as_deref() == Some("hello streamed edit")
    });

    apply_fence_event(&state, FenceEvent::EditAbort);
    harness.wait_until("the abort to restore the original text", |h| {
        renamed(h).as_deref() == Some("hello world")
    });
    stop.store(true, Ordering::Relaxed);
    pump.join().unwrap();
}

/// #1965: a reply turn is invited and can edit the buffer, while a following
/// yield turn still discards edits. One seated model edits on every turn:
/// reply 1 lands, yield 2 is discarded, reply 3 lands.
#[test]
fn a_yield_after_a_reply_still_discards_edits() {
    if !is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let harness = OwnerHarness::start("hello world");
    let (cmd, log) = fake_claude_cmd(&harness, "repeat");
    let mut host =
        crate::pair_host::PairHost::spawn_cmd(&harness.socket, "navigator", None, cmd).unwrap();
    host.send_reply_turn("demo.txt", 0, "a note", "correct this", "hello world")
        .unwrap();
    wait_turn_done(&mut host);
    harness.wait_until("reply 1's edit on the owner", |h| {
        h.doc().as_deref() == Some("1hello world")
    });

    host.send_yield_turn("demo.txt", "1hello world").unwrap();
    wait_turn_done(&mut host);
    let seen = std::fs::read_to_string(&log).unwrap();
    assert!(
        seen.contains("yielded the turn"),
        "the yield turn never reached the model: {seen}"
    );

    // Barrier: edits arrive in order, so once edit 3 lands any leaked edit 2
    // would already be in the doc.
    host.send_reply_turn("demo.txt", 0, "a note", "and again", "1hello world")
        .unwrap();
    wait_turn_done(&mut host);
    harness.wait_until("reply 3's edit on the owner", |h| {
        h.doc().is_some_and(|d| d.starts_with('3'))
    });
    assert_eq!(
        harness.doc().as_deref(),
        Some("31hello world"),
        "the yield's edit must be suppressed"
    );
    drop(host);
}

/// A busy endpoint (503) is asked again after a pause instead of failing the
/// turn; the second attempt's stream is the answer.
#[test]
fn a_busy_endpoint_is_retried_before_the_turn_fails() {
    let harness = OwnerHarness::start("hello world");
    let (state, stop, pump) = pumped_state(&harness);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let ok_body = format!(
        "event: content_block_delta\ndata: {}\n\nevent: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n",
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"fine"}})
    );
    let server = std::thread::spawn(move || {
        let mut served = 0;
        for attempt in 0..2 {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = sock.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&req).to_ascii_lowercase();
                if let Some(h) = text.find("\r\n\r\n") {
                    let cl = text[..h]
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if req.len() >= h + 4 + cl {
                        break;
                    }
                }
            }
            served += 1;
            let resp = if attempt == 0 {
                "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 4\r\nconnection: close\r\n\r\nbusy"
                    .to_string()
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{ok_body}"
                )
            };
            let _ = sock.write_all(resp.as_bytes());
        }
        served
    });
    let (turn_tx, turn_rx) = std::sync::mpsc::channel();
    let mut messages = vec![json!({ "role": "user", "content": "hi" })];
    state.lock().unwrap().turn_active = true;
    local::stream_turn_until(
        &base_url,
        "test-model",
        PAIR_SYSTEM_PROMPT,
        &mut messages,
        &state,
        &turn_tx,
        Instant::now() + Duration::from_secs(30),
    );
    assert_eq!(server.join().unwrap(), 2, "asked twice");
    let end = turn_rx.try_recv().expect("turn ended");
    assert!(!end.is_error, "the retry answered: {}", end.text);
    stop.store(true, Ordering::Relaxed);
    pump.join().unwrap();
}

/// Context accounting: nothing happens under the limit; over it the oldest
/// exchanges go first, whole, keeping the newest turn; a turn that cannot fit
/// alone is reported, not sent.
#[test]
fn context_fit_trims_oldest_exchanges_and_refuses_oversized_turns() {
    use super::context::*;
    use serde_json::json;
    let big = "x".repeat(30_000); // ~10k tokens
    let mk = |role: &str, text: &str| json!({ "role": role, "content": text });
    let mut m = vec![
        mk("user", &big),
        mk("assistant", "ok"),
        mk("user", &big),
        mk("assistant", "ok"),
        mk("user", "now"),
    ];
    assert!(matches!(
        fit("sys", &mut m.clone(), 100_000, 8192),
        Fit::Ok { .. }
    ));
    // 24k window: reserve is a quarter (6k) -> 18k budget: one big turn fits.
    let r = fit("sys", &mut m, 24_000, 6_000);
    assert!(matches!(r, Fit::Trimmed { .. }), "{r:?}");
    assert_eq!(m.last().unwrap()["content"], "now");
    assert_eq!(m[0]["role"], "user");
    assert!(estimate("sys", &m) <= 18_000);
    // A single turn bigger than the whole window is refused, and kept.
    let mut one = vec![mk("user", &"y".repeat(300_000))];
    assert!(matches!(
        fit("sys", &mut one, 24_000, 6_000),
        Fit::TooBig { .. }
    ));
    assert_eq!(one.len(), 1);
    assert!(too_big_message(100_000, 24_000).contains("--context"));
}

/// `local` and the older `ollama` both seat a local endpoint; anything else
/// is the claude CLI.
#[test]
fn local_and_ollama_both_name_a_local_endpoint() {
    for name in ["local", "ollama"] {
        assert_eq!(
            Provider::from_record(Some(name), Some("http://h:1")),
            Provider::Local {
                base_url: "http://h:1".into(),
                context: None,
            },
            "{name}"
        );
        assert!(crate::pair::is_local(Some(name)));
    }
    assert_eq!(
        Provider::from_record(Some("claude"), None),
        Provider::Claude
    );
    assert!(!crate::pair::is_local(None));
}

/// An OpenCode gateway wants a session header; no other host gets one, and a
/// look-alike domain does not count.
#[test]
fn only_opencode_gateways_get_the_session_header() {
    use local::wants_session_header as w;
    assert!(w("https://opencode.ai/inference/go"));
    assert!(w("https://api.opencode.ai/x"));
    assert!(!w("http://localhost:11434"));
    assert!(!w("https://notopencode.ai/x"));
    assert!(!w("https://opencode.ai.evil.example/x"));
    assert!(!w("https://evil.example/opencode.ai"));
}

/// History: trimming keeps the tail starting on a user message; saved local
/// messages round-trip; the claude flags are `--session-id` first and
/// `--resume` once the CLI has the transcript.
#[test]
fn pair_history_trims_roundtrips_and_picks_claude_flags() {
    use super::history::*;
    use serde_json::json;
    let msgs: Vec<_> = (0..10)
        .map(|i| json!({ "role": if i % 2 == 0 { "user" } else { "assistant" }, "content": i }))
        .collect();
    let t = trim(msgs.clone());
    assert!(t.len() <= KEEP_MESSAGES);
    assert_eq!(t[0]["role"], "user");
    assert_eq!(t.last().unwrap()["content"], 9);

    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("pair/x.json");
    history::save_local(&f, &msgs);
    assert_eq!(load_local(&f), t);

    let sess = dir.path().join("s/x.session");
    let cfg = dir.path().join("claude");
    let first = claude_args_in(&sess, &cfg, Mode::On);
    assert_eq!(first[0], "--session-id");
    let id = first[1].clone();
    // The CLI has not written a transcript yet: still a new session, new id.
    assert_eq!(claude_args_in(&sess, &cfg, Mode::On)[0], "--session-id");
    let id2 = std::fs::read_to_string(&sess).unwrap();
    std::fs::create_dir_all(cfg.join("projects/p")).unwrap();
    std::fs::write(cfg.join(format!("projects/p/{id2}.jsonl")), "{}").unwrap();
    assert_eq!(
        claude_args_in(&sess, &cfg, Mode::On),
        vec!["--resume".to_string(), id2.clone()]
    );
    assert_ne!(id, id2);
    // fresh discards; off adds nothing.
    assert_eq!(claude_args_in(&sess, &cfg, Mode::Fresh)[0], "--session-id");
    assert!(claude_args_in(&sess, &cfg, Mode::Off).is_empty());
}

/// A base that already carries an API version keeps it (Gemini's
/// `/v1beta/openai`, OpenAI-style `/v1`); a bare host or prefix gets `/v1`.
#[test]
fn the_endpoint_url_does_not_double_an_api_version() {
    use local::endpoint_url as u;
    let chat = "/v1/chat/completions";
    assert_eq!(
        u(
            "https://generativelanguage.googleapis.com/v1beta/openai",
            chat
        ),
        "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
    );
    assert_eq!(
        u("https://opencode.ai/inference/go/v1/", chat),
        "https://opencode.ai/inference/go/v1/chat/completions"
    );
    assert_eq!(
        u("https://opencode.ai/inference/go", chat),
        "https://opencode.ai/inference/go/v1/chat/completions"
    );
    assert_eq!(
        u("http://localhost:11434", "/v1/messages"),
        "http://localhost:11434/v1/messages"
    );
    assert_eq!(
        u("https://api.example.com/v2", chat),
        "https://api.example.com/v2/chat/completions"
    );
    // Not a version: names that merely start with a v.
    assert_eq!(
        u("https://host/vllm", chat),
        "https://host/vllm/v1/chat/completions"
    );
}

/// A window too small for the usual reserve leaves the answer a quarter of
/// it, and that is what the request may ask for.
#[test]
fn a_small_context_window_caps_the_reply_it_asks_for() {
    assert_eq!(context::reserve(4096, 8192), 1024);
    assert_eq!(context::reserve(131_072, 8192), 8192);
    // A model with more output room keeps it, up to a quarter of the window.
    assert_eq!(context::reserve(131_072, 65_536), 32_768);
    assert_eq!(context::reserve(400_000, 65_536), 65_536);
}

/// The reply may use what the window has left after the prompt, not only the
/// quarter kept for trimming: a 10k prompt in a 128k window leaves room for a
/// 40k reply, and a window that is nearly full still keeps the reserve.
#[test]
fn the_reply_may_use_the_room_the_prompt_leaves() {
    assert_eq!(context::reply_room(128_000, 10_000, 32_000), 118_000);
    assert_eq!(context::reply_room(128_000, 100_000, 32_000), 32_000);
    assert_eq!(context::reply_room(4096, 5000, 1024), 1024);
}

/// A failed model-list fetch does not stand forever, and the picker's list
/// replaces it.
#[test]
fn a_published_list_replaces_a_cached_failure() {
    use super::models::{self, ModelInfo};
    let base = "http://127.0.0.1:1/cache-test";
    models::remember_failure_for_test(base);
    let m = ModelInfo {
        id: "m".into(),
        chat: true,
        wire: None,
        wire_base: None,
        context: None,
        output: Some(32_000),
        training: false,
        free: false,
    };
    models::publish(base, std::slice::from_ref(&m));
    assert_eq!(models::cached_for_test(base), Some(Some(vec![m])));
}

/// History holds whole buffers: nobody else on the machine may read it.
#[cfg(unix)]
#[test]
fn saved_history_is_private_to_the_owner() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("pair/x.messages.json");
    let msgs = vec![serde_json::json!({ "role": "user", "content": "secret" })];
    history::save_local(&f, &msgs);
    history::save_local(&f, &msgs); // a replacement keeps the mode
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&f), 0o600);
    assert_eq!(mode(f.parent().unwrap()), 0o700);
    let leftovers = std::fs::read_dir(f.parent().unwrap()).unwrap().count();
    assert_eq!(leftovers, 1, "no temp file is left behind");
}

const MODEL_LIST: &str = r#"{"object":"list","data":[
 {"id":"deepseek-v4.1-flash","type":"chat","recommended_api":"chat-completions",
  "api":{"chat-completions":{"base_url":"https://x.ai/go/openai/v1"}},
  "limit":{"context":1000000,"output":384000},
  "cost":{"text":{"input":{"price":0.15},"output":{"price":0.6}}},"go":{"training":false}},
 {"id":"qwen3.8-flash","type":"chat","recommended_api":"messages",
  "api":{"messages":{"base_url":"https://x.ai/go/anthropic/v1"}},
  "limit":{"context":1000000,"output":131072},"go":{"training":false}},
 {"id":"grok-4.7","type":"chat","recommended_api":"responses",
  "api":{"responses":{"base_url":"https://x.ai/go/openai/v1"}},"limit":{"context":500000,"output":500000}},
 {"id":"iceman-contributor-free","type":"chat","recommended_api":"chat-completions",
  "api":{"chat-completions":{"base_url":"https://x.ai/go/openai/v1"}},
  "limit":{"context":262144,"output":131072},
  "cost":{"text":{"input":{"price":0},"output":{"price":0}}},"go":{"training":true}},
 {"id":"text-embedding-3-small","type":"embedding","recommended_api":"embeddings"},
 {"id":"plain-model"}
]}"#;

/// The endpoint's list is read for wire, base, limits and the training flag;
/// a plain OpenAI-style entry (id only) stays unclassified.
#[test]
fn the_model_list_is_parsed_for_wire_limits_and_flags() {
    use super::models::{Wire, parse};
    let anthropic =
        parse(r#"{"data":[{"type":"model","id":"chat-1"},{"type":"embedding","id":"vector-1"}]}"#);
    assert!(anthropic[0].usable());
    assert!(!anthropic[1].usable());
    let models = parse(MODEL_LIST);
    assert_eq!(models.len(), 6);
    let ds = &models[0];
    assert_eq!(ds.wire, Some(Wire::OpenAi));
    assert_eq!(ds.wire_base.as_deref(), Some("https://x.ai/go/openai/v1"));
    assert_eq!((ds.context, ds.output), (Some(1_000_000), Some(384_000)));
    assert!(!ds.free && !ds.training && ds.usable());
    assert_eq!(models[1].wire, Some(Wire::Anthropic));
    assert!(!models[2].usable(), "the responses wire is not spoken");
    assert!(models[3].free && models[3].training);
    assert!(models[3].label().contains("trains on your data"));
    assert!(
        !models[4].usable(),
        "an embedding model is not a chat model"
    );
    assert!(models[5].usable() && models[5].wire.is_none());
    // Not a model list at all.
    assert!(parse("<html>").is_empty() && parse("{\"error\":1}").is_empty());
}

/// The model's list entry picks the wire, its base and a reply cap; a pinned
/// wire or an explicit cap wins.
#[test]
fn the_model_entry_configures_the_turn_unless_pinned() {
    let models = super::models::parse(MODEL_LIST);
    let given = "https://x.ai/go";
    let p = local::plan_for_test(Some(&models[0]), given, None, None);
    assert_eq!(p.0, "https://x.ai/go/openai/v1");
    assert!(p.1 == Some("openai") && p.2 == 65_536 && p.3.is_none());
    let p = local::plan_for_test(Some(&models[1]), given, None, None);
    assert_eq!(
        (p.0.as_str(), p.1),
        ("https://x.ai/go/anthropic/v1", Some("anthropic"))
    );
    assert_eq!(p.2, 65_536);
    let p = local::plan_for_test(Some(&models[2]), given, None, None);
    assert_eq!(p.3.as_deref(), Some("responses"));
    // Pinned wire: the base stays, the list's wire is not applied.
    let p = local::plan_for_test(Some(&models[1]), given, Some("openai"), Some(1000));
    assert_eq!((p.0.as_str(), p.1, p.2), (given, None, 1000));
    // No list: today's behaviour.
    let p = local::plan_for_test(None, given, None, None);
    assert_eq!((p.0.as_str(), p.1, p.2), (given, None, 8192));
}

/// A fetch that fails after the picker published a list must not wipe it.
#[test]
fn a_late_failed_fetch_keeps_a_published_list() {
    use super::models::{self, ModelInfo};
    let base = "http://127.0.0.1:1/race-test";
    let m = ModelInfo {
        id: "m".into(),
        chat: true,
        wire: None,
        wire_base: None,
        context: None,
        output: None,
        training: false,
        free: false,
    };
    models::publish(base, std::slice::from_ref(&m));
    assert_eq!(models::fail_for_test(base), Some(vec![m.clone()]));
    assert_eq!(models::cached_for_test(base), Some(Some(vec![m])));
}

/// A claude config directory that cannot be read right now does not erase
/// the saved session id: the run starts a fresh conversation but the id is
/// kept for when the directory is readable again.
#[test]
fn an_unreadable_claude_config_keeps_the_saved_session_id() {
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("x.session");
    std::fs::write(&saved, "keep-me").unwrap();
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    // `projects` is a file: reading it as a directory fails, not NotFound.
    std::fs::write(config.join("projects"), "").unwrap();
    let args = history::claude_args_in(&saved, &config, history::Mode::On);
    assert_eq!(args[0], "--session-id");
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "keep-me");
    // A config with no projects folder at all means no transcript: replaced.
    let empty = dir.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let args = history::claude_args_in(&saved, &empty, history::Mode::On);
    assert_eq!(args[0], "--session-id");
    assert_ne!(std::fs::read_to_string(&saved).unwrap(), "keep-me");
}

/// Anthropic's list marks every entry `"type": "model"`; those are chat
/// models, and an embeddings entry still is not.
#[test]
fn anthropic_model_objects_are_chat_models() {
    let list = super::models::parse(
        r#"{"data":[{"id":"claude-x","type":"model"},{"id":"emb","type":"embedding"}]}"#,
    );
    let chat: Vec<_> = list
        .iter()
        .filter(|m| m.chat)
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(chat, ["claude-x"]);
}

/// A conversation resumes on the same server only: a switch to another one
/// starts empty instead of sending the old transcript there.
#[test]
fn history_is_keyed_by_server() {
    let ws = std::path::Path::new("/w");
    let local = history::local_path(ws, "navigator", "http://localhost:52625/v1");
    assert_eq!(
        local,
        history::local_path(ws, "navigator", "http://localhost:52625/v1/")
    );
    assert_ne!(
        local,
        history::local_path(ws, "navigator", "https://hosted.example/v1")
    );
}

/// "New Conversation" deletes what the seat would resume: the local
/// conversation of that server (the claude session id goes with it).
#[test]
fn forgetting_the_conversation_deletes_what_the_seat_resumes() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    let url = "http://localhost:52625/v1";
    let local = history::local_path(ws, "navigator", url);
    std::fs::create_dir_all(local.parent().unwrap()).unwrap();
    std::fs::write(&local, r#"[{"role":"user","content":"old"}]"#).unwrap();
    history::forget_conversation(ws, "navigator", Some(url)).unwrap();
    assert_eq!(std::fs::read(&local).unwrap(), b"[]");
    std::fs::remove_file(&local).unwrap();
    // Nothing to forget is not an error.
    history::forget_conversation(ws, "navigator", None).unwrap();
    std::fs::create_dir(&local).unwrap();
    assert!(history::forget_conversation(ws, "navigator", Some(url)).is_err());
    std::fs::remove_dir(&local).unwrap();
}

/// A retired seat's late write never lands over its replacement's, and a write
/// made before retirement stays.
#[test]
fn a_retired_seat_does_not_overwrite_its_replacements_history() {
    use std::sync::atomic::AtomicBool;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("h.json");
    let old_seat = AtomicBool::new(false);
    let new_seat = AtomicBool::new(false);
    history::save_local_unless_retired(
        &path,
        &[json!({"role": "user", "content": "old1"})],
        &old_seat,
    );
    // The seat is toggled off and on: the old one retires, the new one saves.
    history::retire(&old_seat);
    history::save_local_unless_retired(
        &path,
        &[json!({"role": "user", "content": "new"})],
        &new_seat,
    );
    // The old worker finishes its turn late.
    history::save_local_unless_retired(
        &path,
        &[json!({"role": "user", "content": "stale"})],
        &old_seat,
    );
    let kept = history::load_local(&path);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["content"], "new");
}

/// A reasoning model's `reasoning_content` deltas never reach the fence
/// machine or the history, but arrive as one `Thinking` event per turn.
#[test]
fn reasoning_content_becomes_one_thinking_event() {
    let harness = OwnerHarness::start("hello world");
    let session = connect_session(&harness.socket, "pilot").unwrap();
    let (ev_tx, ev_rx) = std::sync::mpsc::channel();
    let state = Arc::new(Mutex::new(PairState::new(session, Some(ev_tx))));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let mut sse = String::new();
    for delta in [
        json!({ "reasoning_content": "weigh " }),
        json!({ "reasoning_content": "options" }),
        json!({ "content": "done" }),
    ] {
        let ev = json!({ "choices": [{ "index": 0, "delta": delta }] });
        sse.push_str(&format!("data: {ev}\n\n"));
    }
    sse.push_str("data: [DONE]\n\n");
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().unwrap();
            let req = drain_http_request(&mut sock);
            let resp = if String::from_utf8_lossy(&req).contains("/v1/chat/completions") {
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                     connection: close\r\n\r\n{sse}"
                )
            } else {
                String::from(
                    "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\n\
                     connection: close\r\n\r\n{\"error\":\"Not Found\"}",
                )
            };
            let _ = sock.write_all(resp.as_bytes());
        }
    });
    let (turn_tx, turn_rx) = std::sync::mpsc::channel();
    let mut messages = vec![json!({ "role": "user", "content": "think" })];
    local::stream_turn(
        &base_url,
        "test-model",
        PAIR_SYSTEM_PROMPT,
        &mut messages,
        &state,
        &turn_tx,
    );
    server.join().unwrap();
    assert!(!turn_rx.try_recv().expect("turn ended").is_error);
    let thinking: Vec<String> = ev_rx
        .try_iter()
        .filter_map(|e| match e {
            crate::pair::PairEvent::Thinking(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(thinking, ["weigh options"]);
    assert!(!messages[1].to_string().contains("weigh"), "{messages:?}");
}

fn params<'a>(
    system: &'a str,
    sampler: &'a crate::session::PairTuning,
) -> local::RequestParams<'a> {
    local::RequestParams {
        model: "m",
        system,
        cap: 1000,
        reasoning: None,
        sampler,
    }
}

fn convo() -> Vec<Value> {
    vec![
        json!({ "role": "user", "content": "q1" }),
        json!({ "role": "assistant", "content": "a1" }),
        json!({ "role": "user", "content": "q2" }),
    ]
}

/// The OpenAI wire carries the system prompt as the first message and never
/// a top-level `system`; with no prompt none is invented.
#[test]
fn the_openai_body_puts_the_system_prompt_in_messages() {
    let none = crate::session::PairTuning::default();
    let r = local::request(local::Api::OpenAi, &params("SYS", &none), &convo());
    assert_eq!(r.path, "/v1/chat/completions");
    assert!(r.body.get("system").is_none());
    assert_eq!(
        r.body["messages"][0],
        json!({ "role": "system", "content": "SYS" })
    );
    assert_eq!(r.body["messages"].as_array().unwrap().len(), 4);
    assert_eq!(r.body["max_tokens"], 1000);
    assert!(r.headers.iter().all(|(n, _)| *n != "anthropic-version"));
    let r = local::request(local::Api::OpenAi, &params("", &none), &convo());
    assert_eq!(r.body["messages"].as_array().unwrap().len(), 3);
    assert_eq!(r.body["messages"][0]["role"], "user");
}

/// The Anthropic wire: top-level `system`, only user/assistant messages, the
/// required `max_tokens`, and `anthropic-version` as a header.
#[test]
fn the_anthropic_body_keeps_system_top_level() {
    let none = crate::session::PairTuning::default();
    let r = local::request(local::Api::Anthropic, &params("SYS", &none), &convo());
    assert_eq!(r.path, "/v1/messages");
    assert_eq!(r.body["system"], "SYS");
    assert_eq!(r.body["messages"].as_array().unwrap().len(), 3);
    assert!(
        r.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["role"] != "system")
    );
    assert_eq!(r.body["max_tokens"], 1000);
    assert!(
        r.headers
            .iter()
            .any(|(n, v)| *n == "anthropic-version" && v == "2023-06-01")
    );
    assert!(r.body.get("anthropic-version").is_none());
}

/// The reasoning effort goes out in each wire's own field, and only when set.
#[test]
fn the_reasoning_effort_uses_each_wires_own_field() {
    let none = crate::session::PairTuning::default();
    let mut p = params("S", &none);
    let a = local::request(local::Api::Anthropic, &p, &convo()).body;
    assert!(a.get("output_config").is_none());
    p.reasoning = Some("low");
    let a = local::request(local::Api::Anthropic, &p, &convo()).body;
    assert_eq!(a["output_config"], json!({ "effort": "low" }));
    assert!(a.get("reasoning_effort").is_none() && a.get("thinking").is_none());
    let o = local::request(local::Api::OpenAi, &p, &convo()).body;
    assert_eq!(o["reasoning_effort"], "low");
    assert!(o.get("output_config").is_none());
}

/// A system message already in the conversation wins; there is exactly one
/// system prompt on either wire.
#[test]
fn an_existing_system_message_wins_and_is_never_duplicated() {
    let none = crate::session::PairTuning::default();
    let mut msgs = convo();
    msgs.insert(0, json!({ "role": "system", "content": "OWN" }));
    let r = local::request(local::Api::OpenAi, &params("SYS", &none), &msgs);
    let systems = r.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "system")
        .count();
    assert_eq!(systems, 1);
    assert_eq!(r.body["messages"][0]["content"], "OWN");
    let r = local::request(local::Api::Anthropic, &params("SYS", &none), &msgs);
    assert_eq!(r.body["system"], "OWN");
    assert!(
        r.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["role"] != "system")
    );
}

/// Sampler fields are sent only when set, and each wire gets only its own.
#[test]
fn each_wire_receives_only_the_sampler_fields_it_supports() {
    let none = crate::session::PairTuning::default();
    for api in [local::Api::OpenAi, local::Api::Anthropic] {
        let b = local::request(api, &params("S", &none), &convo()).body;
        for k in [
            "temperature",
            "top_p",
            "top_k",
            "seed",
            "presence_penalty",
            "frequency_penalty",
        ] {
            assert!(b.get(k).is_none(), "{k} is not sent unless set");
        }
    }
    let all = crate::session::PairTuning {
        temperature: Some(0.0),
        top_p: Some(0.8),
        top_k: Some(20),
        seed: Some(7),
        presence_penalty: Some(1.5),
        frequency_penalty: Some(0.25),
        ..Default::default()
    };
    let o = local::request(local::Api::OpenAi, &params("S", &all), &convo()).body;
    assert_eq!(o["temperature"], 0.0);
    assert_eq!(
        (o["top_p"].as_f64(), o["top_k"].as_u64(), o["seed"].as_u64()),
        (Some(0.8), Some(20), Some(7))
    );
    assert_eq!(
        (
            o["presence_penalty"].as_f64(),
            o["frequency_penalty"].as_f64()
        ),
        (Some(1.5), Some(0.25))
    );
    // top_k on the OpenAI wire only when asked for.
    let no_k = crate::session::PairTuning {
        temperature: Some(0.0),
        ..Default::default()
    };
    assert!(
        local::request(local::Api::OpenAi, &params("S", &no_k), &convo())
            .body
            .get("top_k")
            .is_none()
    );
    let a = local::request(local::Api::Anthropic, &params("S", &all), &convo()).body;
    assert_eq!(
        (
            a["temperature"].as_f64(),
            a["top_p"].as_f64(),
            a["top_k"].as_u64()
        ),
        (Some(0.0), Some(0.8), Some(20))
    );
    for k in ["seed", "presence_penalty", "frequency_penalty"] {
        assert!(a.get(k).is_none(), "{k} has no Anthropic field");
    }
    // The Anthropic wire's temperature tops out at 1.
    let hot = crate::session::PairTuning {
        temperature: Some(1.7),
        ..Default::default()
    };
    assert_eq!(
        local::request(local::Api::Anthropic, &params("S", &hot), &convo()).body["temperature"],
        1.0
    );
}

/// After the 404 on /v1/messages the second request is the OpenAI body, not
/// the Anthropic one on a new path: the system prompt reaches the model.
#[test]
fn the_fallback_request_is_rebuilt_in_the_openai_shape() {
    let harness = OwnerHarness::start("hello world");
    let (state, stop, pump) = pumped_state(&harness);
    let (base_url, _paths, bodies, server) = serve_openai_only_recording(vec!["hi"], 2);
    let (turn_tx, _turn_rx) = std::sync::mpsc::channel();
    let mut messages = vec![json!({ "role": "user", "content": "go" })];
    local::stream_turn(
        &base_url,
        "test-model",
        "SYSTEM PROMPT",
        &mut messages,
        &state,
        &turn_tx,
    );
    server.join().unwrap();
    let bodies = bodies.lock().unwrap();
    assert_eq!(bodies[0].0, "/v1/messages");
    assert_eq!(bodies[0].1["system"], "SYSTEM PROMPT");
    assert_eq!(bodies[1].0, "/v1/chat/completions");
    assert!(bodies[1].1.get("system").is_none());
    assert_eq!(
        bodies[1].1["messages"][0],
        json!({ "role": "system", "content": "SYSTEM PROMPT" })
    );
    stop.store(true, Ordering::Relaxed);
    pump.join().unwrap();
}

/// An ask about a file outside the workspace is read-only prose over the
/// selected rows only.
#[test]
fn external_selection_turn_is_read_only_and_scoped() {
    let t =
        compose_external_selection_turn("/usr/include/x.h", (1, 2), "what is this", "a\nb\nc\nd");
    assert!(t.contains("OUTSIDE the workspace"));
    assert!(t.contains("1|b") && t.contains("2|c"));
    assert!(!t.contains("0|a") && !t.contains("3|d"));
    assert!(t.contains("Do NOT emit EDIT or NOTE"));
}

/// A selection-scoped ask carries only the selected rows, numbered by their
/// real file row, and never the rest of the file.
#[test]
fn selection_ask_turn_omits_rest_of_file() {
    let t = compose_ask_turn_selection("a.rs", (2, 3), "explain", "l0\nl1\nl2\nl3\nl4");
    assert!(t.contains("2|l2") && t.contains("3|l3"));
    assert!(!t.contains("l0") && !t.contains("l4"));
    assert!(t.contains("lines 3-4 in your partner's gutter"));
    assert!(t.contains("explain"));
}

/// Text may start a line with a quotation: only a marker's word ends a body.
#[test]
fn a_quotation_at_the_start_of_a_body_line_is_body() {
    let text = "«Bonjour», puis partit.\n«Привет»\n«E»\n<<<<<<< HEAD\n<b>";
    for chunk in [1, 4, 1000] {
        let events = run_chunks(&format!("«EDIT a.md:1-1»\n{text}\n«END»\n"), chunk);
        let body: String = (events.iter())
            .filter_map(|e| match e {
                FenceEvent::EditBody(b) => Some(b.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(body, text, "chunk {chunk}");
        assert!(matches!(events.last(), Some(FenceEvent::EditEnd)));
    }
}

/// The old markers end a body, too, or they would be written into the file.
#[test]
fn an_old_marker_inside_a_body_aborts_it() {
    for chunk in [1, 4, 1000] {
        let events = run_chunks("«EDIT a.md:1-1»\none\n<<<END>>>\nwords\n«END»\n", chunk);
        assert!(events.iter().any(|e| matches!(e, FenceEvent::EditAbort)));
        assert!(!events.iter().any(|e| matches!(e, FenceEvent::EditEnd)));
        let body =
            (events.iter()).filter(|e| matches!(e, FenceEvent::EditBody(b) if b.contains('<')));
        assert_eq!(body.count(), 0, "chunk {chunk}");
    }
}

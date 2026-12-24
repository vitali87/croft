//! One client's connection: its thread, whose typing reaches the PTY, granting and
//! revoking write control and the rules for it, and disconnecting a participant.

use super::*;

/// Constant-time comparison so the owner secret cannot be probed by timing.
fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// Minimum interval between `InputRejected` notices to the same read-only
/// client so key-repeat or a paste burst never floods the control stream (#1044).
const INPUT_REJECTED_COOLDOWN: Duration = Duration::from_millis(1000);

/// Minimum interval between forwarded `RequestWrite` notifications from the
/// same read-only client so repeated presses cannot spam the holder (#1044).
const CONTROL_REQUEST_COOLDOWN: Duration = Duration::from_millis(1500);

/// Whether raw bytes arriving from a read-only client represent an actionable
/// user input (keystroke, paste, or button press) rather than passive terminal
/// noise (focus in/out, mouse motion/release, or terminal query replies) (#1044).
pub(super) fn is_actionable_input(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b != 0x1b {
            return true;
        }
        match bytes.get(i + 1) {
            None => return true, // Lone ESC key.
            Some(b'[') => {
                // X10 / normal mouse: `ESC [ M <btn> <x> <y>` (6 bytes).
                if bytes.get(i + 2) == Some(&b'M') {
                    if i + 6 <= bytes.len() {
                        let cb = bytes[i + 3].saturating_sub(32);
                        let is_motion_or_release = (cb & 32) != 0 || (cb & 3) == 3;
                        if !is_motion_or_release {
                            return true;
                        }
                        i += 6;
                        continue;
                    }
                    return false;
                }
                let Some(end_rel) = bytes[i + 2..]
                    .iter()
                    .position(|c| (0x40..=0x7e).contains(c))
                else {
                    return true;
                };
                let end = i + 2 + end_rel;
                let params = &bytes[i + 2..end];
                let final_byte = bytes[end];
                let passive = match final_byte {
                    // Focus in / focus out (`CSI I`, `CSI O`).
                    b'I' | b'O' if params.is_empty() => true,
                    // SGR mouse release (`CSI < ... m`) or motion (`CSI < b;x;y M` with bit 32).
                    b'm' if params.starts_with(b"<") => true,
                    b'M' if params.starts_with(b"<") => params[1..]
                        .split(|&c| c == b';')
                        .next()
                        .and_then(|n| std::str::from_utf8(n).ok())
                        .and_then(|n| n.parse::<u32>().ok())
                        .is_some_and(|btn| (btn & 32) != 0),
                    // Device attribute / cursor position / DSR / Kitty flag query replies.
                    b'c' if params.starts_with(b"?") || params.starts_with(b">") => true,
                    b'R' | b'n' => true,
                    b'u' if params.starts_with(b"?") => true,
                    _ => false,
                };
                if !passive {
                    return true;
                }
                i = end + 1;
            }
            Some(b']') => {
                // OSC reply (e.g. fg/bg color query): terminated by BEL or ST (`ESC \`).
                let rest = &bytes[i + 2..];
                let mut end = bytes.len();
                let mut j = 0;
                while j < rest.len() {
                    if rest[j] == 0x07 {
                        end = i + 2 + j + 1;
                        break;
                    }
                    if rest[j] == 0x1b && rest.get(j + 1) == Some(&b'\\') {
                        end = i + 2 + j + 2;
                        break;
                    }
                    j += 1;
                }
                i = end;
            }
            Some(_) => return true,
        }
    }
    false
}

/// Serve one client connection until it detaches or its socket dies.
pub(super) fn client_thread(host: &Host, mut stream: UnixStream) {
    let tx = match stream.try_clone() {
        Ok(s) => Arc::new(Mutex::new(s)),
        Err(_) => return,
    };
    let mut reader = FrameReader::new();
    let mut buf = [0u8; 16384];
    let mut my_id: Option<u64> = None;
    let mut privileged = false;
    let mut detached_deliberately = false;
    let mut last_rejected: Option<Instant> = None;
    let mut last_control_request: Option<Instant> = None;
    'conn: loop {
        let n = match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for frame in reader.push(&buf[..n]) {
            match frame {
                Frame::Control(Control::Inner { token })
                    if my_id.is_none() && token == host.token =>
                {
                    privileged = true;
                    let pending_requests = {
                        let mut channels = host.privileged.lock().unwrap();
                        channels.push(Arc::clone(&tx));
                        host.pending_control_requests.lock().unwrap().clone()
                    };
                    // Catch the channel up on who is currently typing and any
                    // pending write-control requests: events announced before
                    // this registration would otherwise never be repeated.
                    let current = *host.last_writer.lock().unwrap();
                    if let Some(id) = current {
                        write_frame_bounded(
                            &mut tx.lock().unwrap(),
                            &encode_control_frame(&Control::Typing { id }),
                            Instant::now() + WRITE_FRAME_DEADLINE,
                        );
                    }
                    for (id, name) in pending_requests {
                        if !write_frame_bounded(
                            &mut tx.lock().unwrap(),
                            &encode_control_frame(&Control::WriteRequested { id, name }),
                            Instant::now() + WRITE_FRAME_DEADLINE,
                        ) {
                            break;
                        }
                    }
                }
                Frame::Control(Control::SilentObserve { client_id, repaint })
                    if my_id.is_none() && !privileged =>
                {
                    let outbox = Outbox::new();
                    outbox.push(&encode_control_frame(&Control::ServerHello {
                        version: String::from(env!("CARGO_PKG_VERSION")),
                    }));
                    let fd = {
                        use std::os::fd::AsRawFd;
                        tx.lock().unwrap().as_raw_fd()
                    };
                    spawn_writer(Arc::clone(&tx), Arc::clone(&outbox), fd);
                    let (pty_cols, pty_rows) = *host.last_size.lock().unwrap();
                    let id = host.next_id.fetch_add(1, Ordering::Relaxed);
                    let mut refused = false;
                    let displaced = {
                        let mut clients = host.clients.lock().unwrap();
                        if host.swapping.load(Ordering::SeqCst) {
                            refused = true;
                            if let Some(seq) =
                                outbox.push_seq(&encode_control_frame(&Control::HostSwap))
                            {
                                host.farewells
                                    .lock()
                                    .unwrap()
                                    .push((Arc::clone(&outbox), seq));
                            }
                        }
                        let displaced: Vec<Client> = if refused || client_id.is_empty() {
                            Vec::new()
                        } else {
                            let (taken, kept): (Vec<Client>, Vec<Client>) =
                                std::mem::take(&mut *clients)
                                    .into_iter()
                                    .partition(|c| c.client_id == client_id);
                            *clients = kept;
                            taken
                        };
                        if !refused {
                            outbox.push(&encode_control_frame(&Control::PtySize {
                                cols: pty_cols,
                                rows: pty_rows,
                            }));
                            clients.push(Client {
                                id,
                                name: String::from("observer"),
                                version: String::new(),
                                cols: 0,
                                rows: 0,
                                control: false,
                                tx: Arc::clone(&tx),
                                fd,
                                outbox: Arc::clone(&outbox),
                                client_id,
                                silent: true,
                                owner: false,
                                active_size: false,
                                deliberately_disconnected: false,
                            });
                        }
                        displaced
                    };
                    if refused {
                        outbox.close_when_drained();
                        break 'conn;
                    }
                    my_id = Some(id);
                    for ghost in displaced {
                        clear_pending_control_request(host, ghost.id);
                        ghost.outbox.kill();
                        shutdown_now(ghost.fd);
                    }
                    if repaint {
                        apply_winsize(host, true);
                    }
                }
                Frame::Control(Control::Hello {
                    name,
                    cols,
                    rows,
                    client_id,
                    version,
                }) if my_id.is_none() && !privileged => {
                    // Answer with our version FIRST: registration below makes
                    // this client a broadcast target, and the ServerHello must
                    // beat any PTY bytes so the attaching client's version
                    // phase ends on the first frame (#53). Queueing it before
                    // the client is registered preserves that ordering
                    // without writing to the socket from this thread: the
                    // outbox is FIFO and its writer is the only producer on
                    // the wire, so a direct write here could otherwise
                    // interleave mid-frame with a broadcast and desync the
                    // peer's FrameReader.
                    let outbox = Outbox::new();
                    outbox.push(&encode_control_frame(&Control::ServerHello {
                        version: String::from(env!("CARGO_PKG_VERSION")),
                    }));
                    let fd = {
                        use std::os::fd::AsRawFd;
                        tx.lock().unwrap().as_raw_fd()
                    };
                    spawn_writer(Arc::clone(&tx), Arc::clone(&outbox), fd);
                    let (pty_cols, pty_rows) = *host.last_size.lock().unwrap();
                    let id = host.next_id.fetch_add(1, Ordering::Relaxed);
                    let mut refused = false;
                    let displaced = {
                        let mut clients = host.clients.lock().unwrap();
                        // This host is replacing its process image (#238):
                        // seating this client would hand it a session that
                        // ends in an EOF at the exec, which reads as "the
                        // session is over" and drops the user out of a
                        // perfectly live session (#321). Send it round to
                        // the successor instead - the listening socket
                        // never unbinds, so the reconnect lands there.
                        // Checked under this lock, the same one the latch is
                        // written under, so the decision cannot straddle it.
                        if host.swapping.load(Ordering::SeqCst) {
                            refused = true;
                            // Queue the goodbye and enrol it in the swap's
                            // delivery fence WHILE HOLDING this lock: the
                            // swap seals the fence by taking the same lock,
                            // so the pair cannot straddle the exec and leave
                            // this client with a bare EOF.
                            if let Some(seq) =
                                outbox.push_seq(&encode_control_frame(&Control::HostSwap))
                            {
                                host.farewells
                                    .lock()
                                    .unwrap()
                                    .push((Arc::clone(&outbox), seq));
                            }
                        }
                        // Evict this client's own earlier registration
                        // (#229). A reconnect after a dead SSH transport
                        // arrives as a brand-new connection while the stale
                        // one is still seated and undetectably half-open;
                        // the client_id match is what lets us tell "the same
                        // client came back" from "a second person joined".
                        // An empty id matches nothing, so clients that send
                        // none are unaffected.
                        // Partition rather than clone field by field: the
                        // ghosts are MOVED out, so a `Client` field added
                        // later cannot be silently dropped on this path.
                        let displaced: Vec<Client> = if refused || client_id.is_empty() {
                            Vec::new()
                        } else {
                            let (taken, kept): (Vec<Client>, Vec<Client>) =
                                std::mem::take(&mut *clients)
                                    .into_iter()
                                    .partition(|c| c.client_id == client_id);
                            *clients = kept;
                            taken
                        };
                        // Write control auto-attaches only when nobody holds
                        // it: the first client, or an owner reattaching after
                        // every control holder left. Everyone else starts as
                        // a read-only observer until granted. A reconnecting
                        // client inherits the control its ghost held, so a
                        // dropped transport never silently demotes the owner
                        // to read-only.
                        // A 0x0 client is a pure observer (`croft record`,
                        // #356): it never shrinks the PTY, and it never takes
                        // control by default either, or a recorder attached
                        // first would leave the next real client read-only.
                        let pure_observer = cols == 0 && rows == 0;
                        let control = displaced.iter().any(|c| c.control)
                            || (!pure_observer && !clients.iter().any(|c| c.control));
                        let owner = displaced.iter().any(|c| c.owner);
                        let active_size = displaced.iter().any(|c| c.active_size);
                        if !refused {
                            outbox.push(&encode_control_frame(&Control::PtySize {
                                cols: pty_cols,
                                rows: pty_rows,
                            }));
                            outbox.push(&encode_control_frame(&Control::SelfRole { id, control }));
                            clients.push(Client {
                                id,
                                name,
                                version,
                                cols,
                                rows,
                                control,
                                tx: Arc::clone(&tx),
                                fd,
                                outbox: Arc::clone(&outbox),
                                client_id,
                                silent: false,
                                owner,
                                active_size,
                                deliberately_disconnected: false,
                            });
                        }
                        displaced
                    };
                    if refused {
                        // The goodbye was queued above, under the clients
                        // lock. It rides this connection's own writer thread
                        // and the outbox is FIFO, so it lands after the
                        // ServerHello rather than interleaving mid-frame.
                        outbox.close_when_drained();
                        break 'conn;
                    }
                    my_id = Some(id);
                    // Tear the ghosts down outside the clients lock: killing
                    // an outbox wakes its writer, and shutdown unblocks the
                    // ghost's client thread so it deregisters (finding
                    // itself already gone) rather than lingering.
                    for ghost in displaced {
                        clear_pending_control_request(host, ghost.id);
                        ghost.outbox.kill();
                        shutdown_now(ghost.fd);
                    }
                    apply_winsize(host, true);
                    update_presence(host);
                }
                Frame::Bytes(bytes) => {
                    let Some(id) = my_id else { continue };
                    let (has_control, cleared_outboxes, my_outbox) = {
                        let mut clients = host.clients.lock().unwrap();
                        let Some(me) = clients.iter().find(|c| c.id == id && !c.silent) else {
                            continue;
                        };
                        let has_control = me.control;
                        let my_outbox = (!has_control).then(|| Arc::clone(&me.outbox));
                        let mut cleared = Vec::new();
                        if has_control {
                            for c in clients.iter_mut() {
                                if c.id != id && c.active_size {
                                    c.active_size = false;
                                    // Return a displaced remote owner (e.g. a narrow phone)
                                    // to 0x0 Fit/Zoom observer so the typing laptop restores
                                    // its full dimensions instead of staying pinned.
                                    if c.owner {
                                        c.cols = 0;
                                        c.rows = 0;
                                    }
                                    cleared.push(Arc::clone(&c.outbox));
                                }
                            }
                        }
                        (has_control, cleared, my_outbox)
                    };
                    if !cleared_outboxes.is_empty() {
                        apply_winsize(host, false);
                        update_presence(host);
                        let notice = encode_control_frame(&Control::SetSizeMode { active: false });
                        let (cols, rows) = *host.last_size.lock().unwrap();
                        let size_frame = encode_control_frame(&Control::PtySize { cols, rows });
                        for outbox in cleared_outboxes {
                            outbox.push(&notice);
                            outbox.push(&size_frame);
                        }
                    }
                    // Server-side enforcement: a read-only client's input
                    // never reaches the PTY (unlike abduco's advisory -r).
                    if has_control {
                        announce_typing(host, id);
                        let mut pty = host.pty_input.lock().unwrap();
                        if pty.write_all(&bytes).and_then(|_| pty.flush()).is_err() {
                            break 'conn;
                        }
                    } else if is_actionable_input(&bytes)
                        && last_rejected.is_none_or(|t| t.elapsed() >= INPUT_REJECTED_COOLDOWN)
                        && let Some(outbox) = my_outbox
                    {
                        last_rejected = Some(Instant::now());
                        outbox.push(&encode_control_frame(&Control::InputRejected));
                    }
                }
                Frame::Control(Control::Resize { cols, rows }) => {
                    let Some(id) = my_id else { continue };
                    let is_silent = {
                        let mut clients = host.clients.lock().unwrap();
                        if let Some(c) = clients.iter_mut().find(|c| c.id == id) {
                            if c.silent {
                                true
                            } else {
                                c.cols = cols;
                                c.rows = rows;
                                false
                            }
                        } else {
                            true
                        }
                    };
                    if !is_silent {
                        apply_winsize(host, false);
                        update_presence(host);
                    }
                }
                Frame::Control(Control::OwnerClaim { token }) => {
                    let Some(id) = my_id else { continue };
                    if !constant_time_eq(&token, &host.owner_token) {
                        continue;
                    }
                    let changed = {
                        let mut clients = host.clients.lock().unwrap();
                        match clients.iter_mut().find(|c| c.id == id && !c.silent) {
                            Some(c) => {
                                let was_control = c.control;
                                c.owner = true;
                                c.control = true;
                                if !was_control {
                                    c.outbox.push(&encode_control_frame(&Control::SelfRole {
                                        id,
                                        control: true,
                                    }));
                                }
                                !was_control
                            }
                            None => false,
                        }
                    };
                    if changed {
                        clear_pending_control_request(host, id);
                        update_presence(host);
                        apply_winsize(host, true);
                    }
                }
                Frame::Control(Control::SetSizeMode { active }) => {
                    let Some(id) = my_id else { continue };
                    let (allowed, changed, outbox) = {
                        let mut clients = host.clients.lock().unwrap();
                        let allowed = clients
                            .iter()
                            .any(|c| c.id == id && !c.silent && (c.owner || c.control));
                        if !allowed {
                            (false, false, None)
                        } else {
                            let mut any = false;
                            let mut sender_outbox = None;
                            for c in clients.iter_mut() {
                                let want = c.id == id && active;
                                if c.active_size != want {
                                    c.active_size = want;
                                    any = true;
                                }
                                if c.id == id {
                                    sender_outbox = Some(Arc::clone(&c.outbox));
                                }
                            }
                            (true, any, sender_outbox)
                        }
                    };
                    if allowed {
                        if changed {
                            // Force a repaint when leaving active reflow so a detached
                            // session (whose PTY stays at its current size) cleanly
                            // redraws every row and status bar for the Fit/Zoom canvas.
                            apply_winsize(host, !active);
                        }
                        if let Some(outbox) = outbox {
                            let (cols, rows) = *host.last_size.lock().unwrap();
                            outbox.push(&encode_control_frame(&Control::PtySize { cols, rows }));
                        }
                    }
                }
                Frame::Control(Control::Grant { id: target }) => {
                    set_control(host, privileged, my_id, target, true);
                }
                Frame::Control(Control::Revoke { id: target }) => {
                    set_control(host, privileged, my_id, target, false);
                }
                Frame::Control(Control::Kick { id: target }) => {
                    kick(host, privileged, my_id, target);
                }
                Frame::Control(Control::Claim) => {
                    if let Some(id) = my_id {
                        set_control(host, privileged, my_id, id, true);
                    }
                }
                Frame::Control(Control::Detach) => {
                    detached_deliberately = true;
                    break 'conn;
                }
                Frame::Control(Control::Kill) => {
                    let allowed = privileged
                        || my_id.is_some_and(|id| {
                            host.clients
                                .lock()
                                .unwrap()
                                .iter()
                                .any(|c| c.id == id && !c.silent && c.owner)
                        });
                    if allowed {
                        terminate_child(host);
                        break 'conn;
                    }
                }
                Frame::Control(Control::RequestWrite) => {
                    let Some(id) = my_id else { continue };
                    let snapshot = {
                        let clients = host.clients.lock().unwrap();
                        let any_holder = clients.iter().any(|c| c.control);
                        clients
                            .iter()
                            .find(|c| c.id == id && !c.silent)
                            .map(|c| (c.name.clone(), c.control, Arc::clone(&c.outbox), any_holder))
                    };
                    let Some((name, already_has_control, outbox, any_holder)) = snapshot else {
                        continue;
                    };
                    if already_has_control {
                        continue;
                    }
                    if !any_holder {
                        set_control(host, false, my_id, id, true);
                    } else if last_control_request
                        .is_none_or(|t| t.elapsed() >= CONTROL_REQUEST_COOLDOWN)
                    {
                        last_control_request = Some(Instant::now());
                        record_and_notify_control_request(host, id, name, &outbox);
                    }
                }
                Frame::Control(Control::DenyWrite { id: target }) => {
                    deny_control_request(host, privileged, my_id, target);
                }
                _ => {}
            }
        }
    }
    if let Some(id) = my_id {
        let (was_silent, should_end_ephemeral) = {
            let mut clients = host.clients.lock().unwrap();
            // Kill the outbox on the way out so this client's writer thread
            // wakes and exits instead of parking on an empty queue forever.
            let (was_silent, was_local, was_deliberate) = clients
                .iter()
                .find(|c| c.id == id)
                .map_or((false, false, false), |c| {
                    c.outbox.kill();
                    (c.silent, !c.silent && !c.owner, c.deliberately_disconnected)
                });
            clients.retain(|c| c.id != id);
            let no_local_left = !clients.iter().any(|c| !c.silent && !c.owner);
            let should_end = host.ephemeral
                && !detached_deliberately
                && !was_deliberate
                && was_local
                && no_local_left
                && !host.swapping.load(Ordering::SeqCst);
            (was_silent, should_end)
        };
        clear_pending_control_request(host, id);
        if !was_silent {
            apply_winsize(host, false);
            update_presence(host);
        }
        if should_end_ephemeral {
            terminate_child(host);
        }
    }
}

/// Tell the privileged channels whose input is about to reach the PTY,
/// only when the writer changed (never per keystroke). Ordered before the
/// PTY write so the attribution precedes the keystrokes it covers.
pub(super) fn announce_typing(host: &Host, id: u64) {
    {
        let mut last = host.last_writer.lock().unwrap();
        if *last == Some(id) {
            return;
        }
        *last = Some(id);
    }
    let frame = encode_control_frame(&Control::Typing { id });
    notify_privileged(host, &frame);
}

/// Forward a control frame to all authenticated privileged channels, dropping
/// any channel whose bounded write times out or fails (#228, #1044).
pub(super) fn notify_privileged(host: &Host, frame: &[u8]) {
    let mut channels = host.privileged.lock().unwrap();
    channels.retain(|tx| {
        write_frame_bounded(
            &mut tx.lock().unwrap(),
            frame,
            Instant::now() + WRITE_FRAME_DEADLINE,
        )
    });
}

/// Record a pending write-control request, queue the guest's `RequestPending`
/// acknowledgement, and broadcast `WriteRequested` under `privileged` so a
/// concurrently registering `Control::Inner` channel receives the request
/// exactly once and no fast denial/grant can outrace `RequestPending` (#1044).
fn record_and_notify_control_request(host: &Host, id: u64, name: String, outbox: &Outbox) {
    let frame = encode_control_frame(&Control::WriteRequested {
        id,
        name: name.clone(),
    });
    let mut channels = host.privileged.lock().unwrap();
    {
        let mut pending = host.pending_control_requests.lock().unwrap();
        if let Some(entry) = pending.iter_mut().find(|(pid, _)| *pid == id) {
            entry.1 = name;
        } else {
            pending.push((id, name));
        }
    }
    outbox.push(&encode_control_frame(&Control::RequestPending));
    channels.retain(|tx| {
        write_frame_bounded(
            &mut tx.lock().unwrap(),
            &frame,
            Instant::now() + WRITE_FRAME_DEADLINE,
        )
    });
}

/// Drop any pending write-control request for `id` once granted, denied, or
/// disconnected (#1044).
fn clear_pending_control_request(host: &Host, id: u64) {
    host.pending_control_requests
        .lock()
        .unwrap()
        .retain(|(pid, _)| *pid != id);
}

/// Notify `target` that its write-control request was denied (#1044).
pub(super) fn deny_control_request(
    host: &Host,
    privileged: bool,
    requester: Option<u64>,
    target: u64,
) {
    let outbox = {
        let clients = host.clients.lock().unwrap();
        let allowed = privileged
            || requester.is_some_and(|id| clients.iter().any(|c| c.id == id && c.control));
        if !allowed {
            return;
        }
        clients
            .iter()
            .find(|c| c.id == target && !c.silent && !c.control)
            .map(|c| Arc::clone(&c.outbox))
    };
    clear_pending_control_request(host, target);
    if let Some(outbox) = outbox {
        outbox.push(&encode_control_frame(&Control::RequestDenied));
    }
}

/// Grant or revoke write control on `target`, but only when the requester
/// is the privileged inner channel or itself holds control: read-only
/// guests cannot promote themselves — with one exception. When NOBODY holds
/// control (the #234 lockout state, however a future bug arrives at it), any
/// participant may claim control for themselves (#235): a vacant roster
/// makes the self-claim safe, and without it the state is a one-way door
/// that only a host kill reopens. Promoting *others* from the floor stays
/// privileged.
pub(super) fn set_control(
    host: &Host,
    privileged: bool,
    requester: Option<u64>,
    target: u64,
    grant: bool,
) {
    {
        let mut clients = host.clients.lock().unwrap();
        if !control_change_allowed(
            privileged,
            requester,
            target,
            grant,
            clients.iter().map(|c| (c.id, c.control)),
        ) {
            return;
        }
        let Some(client) = clients.iter_mut().find(|c| c.id == target && !c.silent) else {
            return;
        };
        if client.control == grant {
            return;
        }
        client.control = grant;
        // Queue role changes in the same order as the roster mutations.
        // The outbox writer does the actual socket I/O outside the lock.
        client
            .outbox
            .push(&encode_control_frame(&Control::SelfRole {
                id: target,
                control: grant,
            }));
    }
    if grant {
        clear_pending_control_request(host, target);
    }
    update_presence(host);
    if grant {
        // Force a clean inner-croft repaint so any client-side read-only
        // banner on the newly granted terminal clears immediately (#1044).
        apply_winsize(host, true);
    }
}

/// The permission rule of [`set_control`], over `(id, holds_control)` pairs
/// so it is testable without a live host. The vacant-claim arm grants no
/// privilege that a vacant roster does not already offer: a fresh attach
/// when nobody holds control gains control by the registration rule, so a
/// claim is the same acquisition without the detach/reattach churn.
pub(super) fn control_change_allowed(
    privileged: bool,
    requester: Option<u64>,
    target: u64,
    grant: bool,
    roster: impl Iterator<Item = (u64, bool)> + Clone,
) -> bool {
    let vacant = !roster.clone().any(|(_, control)| control);
    privileged
        || requester.is_some_and(|id| roster.clone().any(|(cid, control)| cid == id && control))
        || (grant && vacant && requester == Some(target))
}

/// #234 defense in depth: while at least one participant is attached,
/// someone must hold write control. A roster resting all-read-only is a
/// total lockout — read-only input is dropped server-side, and
/// `set_control` normally requires a control holder, so no client could
/// recover the session (observed live 2026-08-22: a single attached
/// participant with `control: false`; only killing the host recovered it).
/// Called after every roster mutation that can remove a holder; grants to
/// the most recent attach (ids are monotonic).
/// The pump's claim trigger: this client is the ONLY attached participant
/// and holds no control — the #234 lockout state, where read-only input is
/// dropped at the host and the participants UI (inner croft, behind that
/// same gate) is unreachable, so no keystroke could ever recover the
/// session. Sole-participant only, on purpose: with others attached,
/// control transfer stays an explicit act (grant, or the fresh-attach rule
/// — see `control_moves_to_next_attacher_after_holder_detaches`), and a
/// guest's pump must never outrace a returning owner. A lone client
/// receiving the roster IS its one participant, so no id bookkeeping is
/// needed.
pub(super) fn sole_participant_lacks_control(participants: &[Participant]) -> bool {
    matches!(participants, [p] if !p.control)
}

/// Disconnect participant `target` (privileged channel or a control holder
/// only). Shutting the stream down unblocks the target's client thread,
/// which then deregisters and updates presence itself.
pub(super) fn kick(host: &Host, privileged: bool, requester: Option<u64>, target: u64) {
    let mut clients = host.clients.lock().unwrap();
    let allowed =
        privileged || requester.is_some_and(|id| clients.iter().any(|c| c.id == id && c.control));
    if !allowed {
        return;
    }
    if let Some(c) = clients.iter_mut().find(|c| c.id == target) {
        c.deliberately_disconnected = true;
        // Kill the outbox too: the writer thread may be parked on a wedged
        // socket, and shutdown alone would leave it holding the stream lock
        // until its deadline expired.
        c.outbox.kill();
        shutdown_now(c.fd);
    }
}

//! Minimal RFC 6455 WebSocket client over TCP or TLS (`rustls` + `crate::net::tls_config`),
//! with zero extra crate dependencies.
//!
//! TLS connections are bridged through a local `UnixStream::pair()` (mirroring
//! `src/web/tls.rs`) so the reader and writer halves can run on separate threads
//! without contending on a single TLS state lock.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};
use rustls::ClientConnection;
use rustls::pki_types::ServerName;

use crate::web::ws::{Message, accept_key};

const OP_CONT: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

/// Cap server frames at 8 MiB (enough for full redraw snapshots with inline images).
const MAX_SERVER_MESSAGE: usize = 8 << 20;

enum PlainStream {
    Tcp(TcpStream),
    Unix(UnixStream),
}

impl PlainStream {
    fn try_clone(&self) -> std::io::Result<Self> {
        match self {
            Self::Tcp(s) => Ok(Self::Tcp(s.try_clone()?)),
            Self::Unix(s) => Ok(Self::Unix(s.try_clone()?)),
        }
    }

    fn shutdown(&self) {
        match self {
            Self::Tcp(s) => {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
            Self::Unix(s) => {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
        }
    }

    fn set_read_timeout(&self, t: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_read_timeout(t),
            Self::Unix(s) => s.set_read_timeout(t),
        }
    }

    fn set_write_timeout(&self, t: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_write_timeout(t),
            Self::Unix(s) => s.set_write_timeout(t),
        }
    }
}

impl Read for PlainStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(s) => s.read(buf),
            Self::Unix(s) => s.read(buf),
        }
    }
}

impl Write for PlainStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(s) => s.write(buf),
            Self::Unix(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.flush(),
            Self::Unix(s) => s.flush(),
        }
    }
}

/// Read half of an open WebSocket client connection.
pub struct WsReader {
    stream: PlainStream,
    buf: Vec<u8>,
    partial: Option<(u8, Vec<u8>)>,
}

/// Thread-safe write half of an open WebSocket client connection.
#[derive(Clone)]
pub struct WsWriter {
    stream: Arc<Mutex<PlainStream>>,
    /// Lock-free shutdown handle so teardown interrupts a blocked `write_all`
    /// immediately without waiting for `stream`.
    shutdown_handle: Arc<PlainStream>,
    /// Set once a partial/failed write or close tears down the connection so no
    /// further frames (including Close) can be appended to a corrupt byte stream.
    broken: Arc<AtomicBool>,
}

impl WsWriter {
    pub fn send_text(&self, text: &str) -> Result<()> {
        self.send_frame(OP_TEXT, text.as_bytes())
    }

    pub fn send_binary(&self, data: &[u8]) -> Result<()> {
        self.send_frame(OP_BINARY, data)
    }

    pub fn send_pong(&self, data: &[u8]) -> Result<()> {
        self.send_frame(OP_PONG, data)
    }

    pub fn send_ping(&self, data: &[u8]) -> Result<()> {
        self.send_frame(OP_PING, data)
    }

    pub fn close(&self) {
        if !self.broken.swap(true, Ordering::SeqCst)
            && let Ok(mut s) = self.stream.try_lock()
            && let Ok(frame) = encode_client_frame(OP_CLOSE, &[])
        {
            let _ = s.write_all(&frame);
            let _ = s.flush();
        }
        self.shutdown_handle.shutdown();
    }

    fn send_frame(&self, opcode: u8, payload: &[u8]) -> Result<()> {
        if self.broken.load(Ordering::SeqCst) {
            bail!("WebSocket connection closed");
        }
        let frame = encode_client_frame(opcode, payload)?;
        let mut s = self
            .stream
            .lock()
            .map_err(|_| anyhow::anyhow!("ws writer lock poisoned"))?;
        if self.broken.load(Ordering::SeqCst) {
            bail!("WebSocket connection closed");
        }
        if let Err(e) = s.write_all(&frame).and_then(|()| s.flush()) {
            self.broken.store(true, Ordering::SeqCst);
            self.shutdown_handle.shutdown();
            return Err(e).context("writing WebSocket frame");
        }
        Ok(())
    }
}

impl WsReader {
    /// Configure the underlying read timeout (used for heartbeat/pong checks).
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.stream.set_read_timeout(timeout)
    }

    /// Read the next complete WebSocket message from the server.
    /// Returns `Ok(None)` on clean EOF or Close frame.
    pub fn next_message(&mut self) -> Result<Option<Message>> {
        let mut tmp = [0u8; 32 * 1024];
        loop {
            if let Some(msg) = self.try_decode()? {
                return Ok(Some(msg));
            }
            let n = match self.stream.read(&mut tmp) {
                Ok(n) => n,
                Err(e) => return Err(e).context("reading WebSocket"),
            };
            if n == 0 {
                return Ok(None);
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }

    fn try_decode(&mut self) -> Result<Option<Message>> {
        loop {
            if self.buf.len() < 2 {
                return Ok(None);
            }
            let fin = self.buf[0] & 0x80 != 0;
            let opcode = self.buf[0] & 0x0F;
            let masked = self.buf[1] & 0x80 != 0;
            let (len, mut at) = match self.buf[1] & 0x7F {
                126 if self.buf.len() >= 4 => {
                    (u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize, 4)
                }
                127 if self.buf.len() >= 10 => {
                    let mut n = [0u8; 8];
                    n.copy_from_slice(&self.buf[2..10]);
                    (u64::from_be_bytes(n) as usize, 10)
                }
                126 | 127 => return Ok(None),
                n => (n as usize, 2),
            };
            if len > MAX_SERVER_MESSAGE {
                bail!("server WebSocket frame exceeds cap ({len} bytes)");
            }
            let mask_len = if masked { 4 } else { 0 };
            if self.buf.len() < at + mask_len + len {
                return Ok(None);
            }
            let mask = if masked {
                let m = [
                    self.buf[at],
                    self.buf[at + 1],
                    self.buf[at + 2],
                    self.buf[at + 3],
                ];
                at += 4;
                Some(m)
            } else {
                None
            };
            let mut payload = self.buf[at..at + len].to_vec();
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i % 4];
                }
            }
            self.buf.drain(..at + len);
            let whole = match opcode {
                OP_PING => return Ok(Some(Message::Ping(payload))),
                OP_PONG => return Ok(Some(Message::Pong)),
                OP_CLOSE => return Ok(Some(Message::Close)),
                OP_TEXT | OP_BINARY if self.partial.is_none() => {
                    if fin {
                        (opcode, payload)
                    } else {
                        self.partial = Some((opcode, payload));
                        continue;
                    }
                }
                OP_CONT => {
                    let Some((op, mut acc)) = self.partial.take() else {
                        bail!("unexpected WebSocket continuation frame");
                    };
                    acc.extend_from_slice(&payload);
                    if acc.len() > MAX_SERVER_MESSAGE {
                        bail!("reassembled WebSocket message exceeds cap");
                    }
                    if !fin {
                        self.partial = Some((op, acc));
                        continue;
                    }
                    (op, acc)
                }
                _ => bail!("unexpected WebSocket opcode {opcode}"),
            };
            return Ok(Some(match whole {
                (OP_TEXT, bytes) => {
                    Message::Text(String::from_utf8(bytes).context("non-UTF-8 text frame")?)
                }
                (_, bytes) => Message::Binary(bytes),
            }));
        }
    }
}

/// Connect to a `ws://` or `wss://` endpoint with optional extra headers,
/// honoring the same proxy and `NO_PROXY` bypass environment rules as `crate::net`.
pub fn connect(url_str: &str, headers: &[(&str, &str)]) -> Result<(WsWriter, WsReader)> {
    let proxy = crate::net::proxy_for_url(url_str);
    connect_with_proxy(url_str, headers, proxy.as_deref())
}

fn connect_tcp(addr_str: &str, deadline: Instant) -> Result<TcpStream> {
    let addrs: Vec<_> = addr_str
        .to_socket_addrs()
        .with_context(|| format!("resolving {addr_str}"))?
        .collect();
    let mut tcp_opt = None;
    let mut last_err = None;
    for addr in addrs {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("timed out connecting to {addr_str}");
        }
        match TcpStream::connect_timeout(&addr, remaining) {
            Ok(s) => {
                tcp_opt = Some(s);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let tcp = match tcp_opt {
        Some(s) => s,
        None => {
            return Err(last_err
                .map(anyhow::Error::from)
                .unwrap_or_else(|| anyhow::anyhow!("no addresses resolved for {addr_str}"))
                .context(format!("connecting to {addr_str}")));
        }
    };
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(10)));
    Ok(tcp)
}

fn read_http_head(stream: &mut PlainStream, deadline: Instant, what: &str) -> Result<String> {
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("timed out reading {what}");
        }
        stream.set_read_timeout(Some(remaining))?;
        if head.len() >= 16 * 1024 || stream.read(&mut b)? == 0 {
            bail!("incomplete HTTP response during {what}");
        }
        head.push(b[0]);
    }
    Ok(String::from_utf8_lossy(&head).into_owned())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn tunnel_via_proxy(
    proxy_raw: &str,
    target_authority: &str,
    deadline: Instant,
) -> Result<PlainStream> {
    let proxy_with_scheme = if proxy_raw.contains("://") {
        proxy_raw.to_string()
    } else {
        format!("http://{proxy_raw}")
    };
    let proxy_url = url::Url::parse(&proxy_with_scheme)
        .with_context(|| format!("parsing proxy URL {proxy_raw:?}"))?;
    let proxy_tls = match proxy_url.scheme() {
        "http" => false,
        "https" => true,
        other => bail!("unsupported proxy scheme {other:?} for WebSocket relay"),
    };
    let proxy_host = proxy_url
        .host_str()
        .context("proxy URL missing host")?
        .to_string();
    let proxy_port = proxy_url
        .port_or_known_default()
        .context("proxy URL missing port")?;
    let tcp = connect_tcp(&format!("{proxy_host}:{proxy_port}"), deadline)?;
    let mut stream = if proxy_tls {
        PlainStream::Unix(wrap_client_tls(
            PlainStream::Tcp(tcp),
            proxy_host.trim_matches(['[', ']']),
        )?)
    } else {
        PlainStream::Tcp(tcp)
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    anyhow::ensure!(!remaining.is_zero(), "timed out before proxy CONNECT");
    stream.set_read_timeout(Some(remaining))?;
    stream.set_write_timeout(Some(remaining))?;

    let mut req = format!(
        "CONNECT {target_authority} HTTP/1.1\r\n\
         Host: {target_authority}\r\n\
         Proxy-Connection: Keep-Alive\r\n"
    );
    if !proxy_url.username().is_empty() || proxy_url.password().is_some() {
        let user = percent_decode(proxy_url.username());
        let pass = proxy_url.password().map(percent_decode).unwrap_or_default();
        let cred = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        req.push_str(&format!("Proxy-Authorization: Basic {cred}\r\n"));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .context("sending proxy CONNECT")?;
    stream.flush()?;

    let head = read_http_head(&mut stream, deadline, "proxy CONNECT response")?;
    let status = head.split("\r\n").next().unwrap_or_default();
    if status.split_whitespace().nth(1) != Some("200") {
        bail!("proxy CONNECT to {target_authority} rejected: {status}");
    }
    Ok(stream)
}

fn connect_with_proxy(
    url_str: &str,
    headers: &[(&str, &str)],
    proxy_url: Option<&str>,
) -> Result<(WsWriter, WsReader)> {
    let parsed = url::Url::parse(url_str).with_context(|| format!("parsing {url_str}"))?;
    let tls = match parsed.scheme() {
        "wss" => true,
        "ws" => false,
        other => bail!("unsupported WebSocket scheme {other:?}"),
    };
    let host = parsed
        .host_str()
        .context("WebSocket URL missing host")?
        .to_string();
    let port = parsed
        .port_or_known_default()
        .context("WebSocket URL missing port")?;
    let mut path = parsed.path().to_string();
    if path.is_empty() {
        path.push('/');
    }
    if let Some(q) = parsed.query() {
        path.push('?');
        path.push_str(q);
    }

    let deadline = Instant::now() + Duration::from_secs(15);
    let addr_str = format!("{host}:{port}");
    let transport = match proxy_url {
        Some(proxy) => tunnel_via_proxy(proxy, &addr_str, deadline)?,
        None => PlainStream::Tcp(connect_tcp(&addr_str, deadline)?),
    };

    let mut stream = if tls {
        PlainStream::Unix(wrap_client_tls(transport, host.trim_matches(['[', ']']))?)
    } else {
        transport
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    anyhow::ensure!(!remaining.is_zero(), "timed out before WebSocket upgrade");
    stream.set_read_timeout(Some(remaining))?;
    stream.set_write_timeout(Some(remaining))?;

    let mut key_raw = [0u8; 16];
    SystemRandom::new()
        .fill(&mut key_raw)
        .map_err(|_| anyhow::anyhow!("RNG failed"))?;
    let key_b64 = base64::engine::general_purpose::STANDARD.encode(key_raw);
    let expected_accept = accept_key(&key_b64);

    let host_header = match (tls, port) {
        (true, 443) | (false, 80) => host.clone(),
        _ => format!("{host}:{port}"),
    };
    let mut req = format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {host_header}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key_b64}\r\n\
         Sec-WebSocket-Version: 13\r\n"
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .context("sending WebSocket upgrade")?;
    stream.flush()?;

    let head_str = read_http_head(&mut stream, deadline, "WebSocket upgrade response")?;
    let mut lines = head_str.split("\r\n");
    let status = lines.next().unwrap_or_default();
    if !status.contains(" 101 ") {
        bail!("WebSocket upgrade rejected: {status}");
    }
    let mut accept_ok = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("sec-websocket-accept")
            && v.trim() == expected_accept
        {
            accept_ok = true;
        }
    }
    if !accept_ok {
        bail!("WebSocket server returned missing or invalid Sec-WebSocket-Accept");
    }

    stream.set_read_timeout(None)?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let write_half = stream.try_clone().context("cloning WebSocket stream")?;
    let shutdown_handle = stream.try_clone().context("cloning shutdown handle")?;
    Ok((
        WsWriter {
            stream: Arc::new(Mutex::new(write_half)),
            shutdown_handle: Arc::new(shutdown_handle),
            broken: Arc::new(AtomicBool::new(false)),
        },
        WsReader {
            stream,
            buf: Vec::new(),
            partial: None,
        },
    ))
}

/// Encode one masked RFC 6455 client frame (clients MUST mask every frame).
pub(crate) fn encode_client_frame(opcode: u8, payload: &[u8]) -> Result<Vec<u8>> {
    let mut mask = [0u8; 4];
    SystemRandom::new()
        .fill(&mut mask)
        .map_err(|_| anyhow::anyhow!("RNG failed"))?;
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | opcode);
    match payload.len() {
        n if n < 126 => out.push(0x80 | (n as u8)),
        n if n <= u16::MAX as usize => {
            out.push(0x80 | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(&mask);
    for (i, b) in payload.iter().enumerate() {
        out.push(b ^ mask[i % 4]);
    }
    Ok(out)
}

fn flush_tls(tls: &mut ClientConnection, transport: &mut PlainStream) -> std::io::Result<()> {
    while tls.wants_write() {
        tls.write_tls(transport)?;
    }
    Ok(())
}

/// Wrap `transport` in a client TLS session and return the plaintext side of a
/// local Unix socketpair so reader and writer threads run independently.
fn wrap_client_tls(mut transport: PlainStream, host: &str) -> Result<UnixStream> {
    let server_name = ServerName::try_from(host.to_string())
        .map_err(|_| anyhow::anyhow!("invalid TLS server name: {host}"))?;
    let tls = ClientConnection::new(crate::net::tls_config(), server_name)
        .context("creating TLS client connection")?;
    let tls = Arc::new(Mutex::new(tls));
    let (ours, theirs) = UnixStream::pair().context("creating TLS socketpair")?;
    let _ = ours.set_write_timeout(Some(Duration::from_secs(10)));

    // Kick off ClientHello immediately so the handshake starts before writes.
    {
        let mut t = tls.lock().unwrap();
        flush_tls(&mut t, &mut transport).context("sending TLS ClientHello")?;
    }

    // Network -> plaintext.
    {
        let tls = Arc::clone(&tls);
        let mut from_net = transport.try_clone()?;
        let mut to_net = transport.try_clone()?;
        let mut to_plain = ours.try_clone()?;
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
            let mut plain = vec![0u8; 16 * 1024];
            'pump: while let Ok(n) = from_net.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut received = Vec::new();
                let mut ended = false;
                {
                    let mut tls = tls.lock().unwrap();
                    let mut input = &buf[..n];
                    while !input.is_empty() {
                        if tls.read_tls(&mut input).is_err() {
                            break 'pump;
                        }
                        let processed = tls.process_new_packets();
                        if flush_tls(&mut tls, &mut to_net).is_err() || processed.is_err() {
                            break 'pump;
                        }
                    }
                    loop {
                        match tls.reader().read(&mut plain) {
                            Ok(0) => {
                                ended = true;
                                break;
                            }
                            Ok(k) => received.extend_from_slice(&plain[..k]),
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(_) => {
                                ended = true;
                                break;
                            }
                        }
                    }
                }
                if !received.is_empty() && to_plain.write_all(&received).is_err() {
                    break;
                }
                if ended {
                    break;
                }
            }
            let _ = to_plain.shutdown(std::net::Shutdown::Write);
        });
    }

    // Plaintext -> network.
    std::thread::spawn(move || {
        let mut from_plain = ours;
        let mut buf = vec![0u8; 16 * 1024];
        while let Ok(n) = from_plain.read(&mut buf) {
            if n == 0 {
                break;
            }
            let mut tls = tls.lock().unwrap();
            if tls.writer().write_all(&buf[..n]).is_err()
                || flush_tls(&mut tls, &mut transport).is_err()
            {
                break;
            }
        }
        let mut tls = tls.lock().unwrap();
        tls.send_close_notify();
        let _ = flush_tls(&mut tls, &mut transport);
        transport.shutdown();
    });

    Ok(theirs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn ws_writer_shuts_down_after_write_error_without_appending_close_frame() {
        let (ours, mut peer) = UnixStream::pair().unwrap();
        ours.set_write_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        peer.set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();

        let writer = WsWriter {
            stream: Arc::new(Mutex::new(PlainStream::Unix(ours.try_clone().unwrap()))),
            shutdown_handle: Arc::new(PlainStream::Unix(ours)),
            broken: Arc::new(AtomicBool::new(false)),
        };

        // Flood the Unix socket buffer without reading so write_all times out mid-frame.
        let big = vec![b'x'; 2 * 1024 * 1024];
        assert!(
            writer.send_binary(&big).is_err(),
            "stalled peer must trigger write timeout"
        );
        assert!(
            writer.broken.load(Ordering::SeqCst),
            "write failure must mark connection broken"
        );
        // Subsequent sends fail fast without writing any bytes, and close() must not append OP_CLOSE.
        assert!(writer.send_text("after-break").is_err());
        writer.close();

        // Drain whatever partial bytes were buffered before shutdown; peer must reach EOF cleanly.
        let mut drained = Vec::new();
        let _ = peer.read_to_end(&mut drained);
        assert!(
            drained.len() < big.len(),
            "connection must have closed mid-write instead of queuing follow-up frames"
        );
    }

    #[test]
    fn connect_through_http_connect_proxy_tunnels_websocket_with_auth() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            // 1. Read HTTP CONNECT request.
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                conn.read_exact(&mut b).unwrap();
                head.push(b[0]);
            }
            let connect_head = String::from_utf8_lossy(&head);
            assert!(
                connect_head.starts_with("CONNECT relay.example:443 HTTP/1.1\r\n"),
                "unexpected CONNECT line: {connect_head}"
            );
            let expected_auth = base64::engine::general_purpose::STANDARD.encode("user:p@ss");
            assert!(
                connect_head.contains(&format!("Proxy-Authorization: Basic {expected_auth}\r\n")),
                "missing decoded Proxy-Authorization header: {connect_head}"
            );
            conn.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .unwrap();

            // 2. Now behave as the tunneled WebSocket endpoint and complete RFC 6455 upgrade.
            let mut ws_head = Vec::new();
            while !ws_head.ends_with(b"\r\n\r\n") {
                conn.read_exact(&mut b).unwrap();
                ws_head.push(b[0]);
            }
            let ws_str = String::from_utf8_lossy(&ws_head);
            let key = ws_str
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| v.trim().to_string())
                })
                .expect("Sec-WebSocket-Key");
            let accept = accept_key(&key);
            conn.write_all(
                format!(
                    "HTTP/1.1 101 Switching Protocols\r\n\
                     Upgrade: websocket\r\n\
                     Connection: Upgrade\r\n\
                     Sec-WebSocket-Accept: {accept}\r\n\r\n"
                )
                .as_bytes(),
            )
            .unwrap();

            // Send an unmasked server text frame `"ok"` through the tunnel.
            conn.write_all(&[0x81, 0x02, b'o', b'k']).unwrap();
            conn.flush().unwrap();
        });

        let proxy_url = format!("http://user:p%40ss@127.0.0.1:{proxy_port}");
        let (writer, mut reader) = connect_with_proxy(
            "ws://relay.example:443/ws/machine",
            &[("Authorization", "Bearer tok")],
            Some(&proxy_url),
        )
        .expect("WebSocket connection through HTTP CONNECT proxy");
        assert!(matches!(
            reader.next_message().unwrap(),
            Some(Message::Text(ref s)) if s == "ok"
        ));
        writer.close();
        server.join().unwrap();
    }
}

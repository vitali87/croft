//! Outbound HTTP setup shared by croft’s ureq clients (#872, #1033):
//! which proxy a request goes through and which certificate authorities it
//! trusts, decided in one place so a download works wherever curl does.
//!
//! ureq on its own trusts only the Mozilla roots compiled into the binary and
//! ignores `HTTPS_PROXY`. Behind a TLS-inspecting gateway (Zscaler, Netskope
//! and the like) every certificate is re-signed by a CA that only the
//! platform store knows, so each download failed with "UnknownIssuer" while
//! curl, pip and cargo on the same machine worked.

use std::fmt;
use std::io::{Read, Write};
use std::net::IpAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rustls::pki_types::{CertificateDer, ServerName};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectProxyConnector, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout,
    TcpConnector, Transport, TransportAdapter,
};

mod cancel;
pub(crate) use cancel::RequestCancel;

/// Builder for a [`ureq::Agent`] wired with croft's proxy selection and
/// combined Mozilla + platform CA trust store.
pub struct AgentBuilder {
    proxy: Option<ureq::Proxy>,
    timeout_global: Option<Duration>,
    timeout_connect: Option<Duration>,
    timeout_read: Option<Duration>,
    cancel: Option<RequestCancel>,
    max_redirects: Option<u32>,
    http_status_as_error: Option<bool>,
    allow_non_standard_methods: Option<bool>,
    tls: Arc<rustls::ClientConfig>,
}

impl AgentBuilder {
    fn new(proxy: Option<ureq::Proxy>, tls: Arc<rustls::ClientConfig>) -> Self {
        Self {
            proxy,
            timeout_global: None,
            timeout_connect: None,
            timeout_read: None,
            cancel: None,
            max_redirects: None,
            http_status_as_error: None,
            allow_non_standard_methods: None,
            tls,
        }
    }

    /// Give a single-request client a way to interrupt blocked socket I/O.
    pub(crate) fn cancellable(mut self, cancel: RequestCancel) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// Set a global end-to-end timeout for each request made on the agent.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout_global = Some(timeout);
        self
    }

    /// Set the connection establishment (TCP + TLS handshake) timeout.
    pub fn timeout_connect(mut self, timeout: Duration) -> Self {
        self.timeout_connect = Some(timeout);
        self
    }

    /// Set a per-read idle timeout for receiving response headers and body
    /// chunks (never a cumulative ceiling across a slow, actively-progressing
    /// streaming download).
    pub fn timeout_read(mut self, timeout: Duration) -> Self {
        self.timeout_read = Some(timeout);
        self
    }

    /// Set the maximum number of HTTP redirects to follow (`0` returns 3xx as a response).
    pub fn redirects(mut self, max: u32) -> Self {
        self.max_redirects = Some(max);
        self
    }

    /// Whether 4xx/5xx HTTP status codes are returned as `Err(ureq::Error::StatusCode(_))`.
    pub fn http_status_as_error(mut self, flag: bool) -> Self {
        self.http_status_as_error = Some(flag);
        self
    }

    /// Whether custom/non-standard HTTP methods are permitted.
    pub fn allow_non_standard_methods(mut self, flag: bool) -> Self {
        self.allow_non_standard_methods = Some(flag);
        self
    }

    /// Finalize the [`ureq::Agent`] using croft's TLS connector chain.
    pub fn build(self) -> ureq::Agent {
        let mut cfg = ureq::Agent::config_builder().proxy(self.proxy);
        if let Some(d) = self.timeout_global {
            cfg = cfg.timeout_global(Some(d));
        }
        if let Some(d) = self.timeout_connect {
            cfg = cfg.timeout_connect(Some(d));
        }
        if let Some(n) = self.max_redirects {
            cfg = cfg.max_redirects(n);
        }
        if let Some(b) = self.http_status_as_error {
            cfg = cfg.http_status_as_error(b);
        }
        if let Some(b) = self.allow_non_standard_methods {
            cfg = cfg.allow_non_standard_methods(b);
        }
        let connector = ()
            .chain(CroftProxyConnector)
            .chain(cancel::CancelConnector(self.cancel))
            .chain(TcpConnector::default())
            .chain(ReadTimeoutConnector {
                timeout: self.timeout_read,
            })
            .chain(CroftRustlsConnector { config: self.tls });
        ureq::Agent::with_parts(cfg.build(), connector, DefaultResolver::default())
    }
}

/// Proxy connector that uses HTTP forward-proxy requests (absolute-form URI)
/// for plaintext `http://` targets and HTTP `CONNECT` tunnels for `https://`
/// targets, resetting `is_tls()` on established tunnels so downstream
/// [`CroftRustlsConnector`] always authenticates the target origin even when
/// the proxy itself is reached over HTTPS.
#[derive(Debug)]
struct CroftProxyConnector;

/// Wrapper around an established CONNECT tunnel whose `is_tls()` reports
/// `false` because TLS to the target origin has not yet been negotiated inside
/// the tunnel (even if the outer hop to the proxy used TLS).
struct ConnectTunnelTransport(Box<dyn Transport>);

impl fmt::Debug for ConnectTunnelTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ConnectTunnelTransport")
            .field(&self.0)
            .finish()
    }
}

impl Transport for ConnectTunnelTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.0.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.0.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.0.await_input(timeout)
    }

    fn is_open(&mut self) -> bool {
        self.0.is_open()
    }

    fn is_tls(&self) -> bool {
        false
    }
}

/// Transport wrapper for plaintext `http://` requests sent through an HTTP or
/// HTTPS forward proxy: rewrites the origin-form request line into
/// absolute-form (`METHOD http://host[:port]/path HTTP/1.1`), injects
/// `Proxy-Authorization` when configured, and disables pool reuse so each
/// request cleanly frames its own target.
struct ForwardProxyTransport {
    inner: Box<dyn Transport>,
    buffers: LazyBuffers,
    origin_prefix: String,
    proxy_auth: Option<String>,
    header_buf: Vec<u8>,
    request_line_sent: bool,
}

impl fmt::Debug for ForwardProxyTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForwardProxyTransport")
            .field("origin_prefix", &self.origin_prefix)
            .finish()
    }
}

fn write_all_to_transport(
    inner: &mut dyn Transport,
    mut data: &[u8],
    timeout: NextTimeout,
) -> Result<(), ureq::Error> {
    while !data.is_empty() {
        let out = inner.buffers().output();
        let n = data.len().min(out.len());
        out[..n].copy_from_slice(&data[..n]);
        inner.transmit_output(n, timeout)?;
        data = &data[n..];
    }
    Ok(())
}

fn rewrite_forward_proxy_request_line(
    header_buf: &[u8],
    crlf_pos: usize,
    origin_prefix: &str,
    proxy_auth: Option<&str>,
) -> Vec<u8> {
    let line = &header_buf[..crlf_pos];
    let mut out = Vec::with_capacity(
        header_buf.len() + origin_prefix.len() + proxy_auth.map_or(0, str::len) + 1,
    );
    if let Some(sp1) = line.iter().position(|&b| b == b' ')
        && let Some(rel_sp2) = line[sp1 + 1..].iter().rposition(|&b| b == b' ')
    {
        let sp2 = sp1 + 1 + rel_sp2;
        let target = &line[sp1 + 1..sp2];
        out.extend_from_slice(&line[..=sp1]);
        if target.starts_with(b"http://") || target.starts_with(b"https://") || target == b"*" {
            out.extend_from_slice(target);
        } else {
            out.extend_from_slice(origin_prefix.as_bytes());
            if !target.starts_with(b"/") {
                out.push(b'/');
            }
            out.extend_from_slice(target);
        }
        out.extend_from_slice(&line[sp2..]);
    } else {
        out.extend_from_slice(line);
    }
    out.extend_from_slice(b"\r\n");
    if let Some(auth) = proxy_auth {
        out.extend_from_slice(auth.as_bytes());
    }
    out.extend_from_slice(&header_buf[crlf_pos + 2..]);
    out
}

impl Transport for ForwardProxyTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        let chunk = &self.buffers.output()[..amount];
        if self.request_line_sent {
            return write_all_to_transport(&mut *self.inner, chunk, timeout);
        }
        self.header_buf.extend_from_slice(chunk);
        let Some(crlf_pos) = self.header_buf.windows(2).position(|w| w == b"\r\n") else {
            return Ok(());
        };
        let rewritten = rewrite_forward_proxy_request_line(
            &self.header_buf,
            crlf_pos,
            &self.origin_prefix,
            self.proxy_auth.as_deref(),
        );
        self.header_buf.clear();
        self.request_line_sent = true;
        write_all_to_transport(&mut *self.inner, &rewritten, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        if self.inner.buffers().input().is_empty() {
            let made_progress = self.inner.await_input(timeout)?;
            if !made_progress {
                return Ok(false);
            }
        }
        let dst = self.buffers.input_append_buf();
        if dst.is_empty() {
            return Ok(false);
        }
        let n = {
            let src = self.inner.buffers().input();
            let n = src.len().min(dst.len());
            dst[..n].copy_from_slice(&src[..n]);
            n
        };
        self.inner.buffers().input_consume(n);
        self.buffers.input_appended(n);
        Ok(n > 0)
    }

    fn is_open(&mut self) -> bool {
        // Never pool forward-proxy transports so every HTTP request rewrites
        // its own absolute-form request line on a fresh connection.
        false
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

impl<In: Transport> Connector<In> for CroftProxyConnector {
    type Out = Either<In, Box<dyn Transport>>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        if let Some(transport) = chained {
            return Ok(Some(Either::A(transport)));
        }
        let Some(proxy) = details.config.proxy() else {
            return Ok(None);
        };
        if !matches!(
            proxy.protocol(),
            ureq::ProxyProtocol::Http | ureq::ProxyProtocol::Https
        ) || proxy.is_no_proxy(details.uri)
        {
            return Ok(None);
        }
        if details.needs_tls() {
            return match ConnectProxyConnector::default().connect(details, None::<In>)? {
                Some(Either::B(tunnel)) => {
                    Ok(Some(Either::B(Box::new(ConnectTunnelTransport(tunnel)))))
                }
                Some(Either::A(other)) => Ok(Some(Either::A(other))),
                None => Ok(None),
            };
        }

        let proxy_uri = proxy.uri();
        let proxy_config = ureq::config::Config::builder()
            .proxy(None)
            .no_delay(details.config.no_delay())
            .ip_family(details.config.ip_family())
            .input_buffer_size(details.config.input_buffer_size())
            .output_buffer_size(details.config.output_buffer_size())
            .build();
        let proxy_addrs = details
            .resolver
            .resolve(proxy_uri, &proxy_config, details.timeout)?;
        let proxy_details = ConnectionDetails {
            uri: proxy_uri,
            addrs: proxy_addrs,
            config: &proxy_config,
            request_level: details.request_level,
            resolver: details.resolver,
            now: details.now,
            timeout: details.timeout,
            current_time: details.current_time.clone(),
            run_connector: details.run_connector.clone(),
        };
        let inner = (details.run_connector)(&proxy_details)?;

        let scheme = details.uri.scheme_str().unwrap_or("http");
        let authority = details
            .uri
            .authority()
            .ok_or_else(|| ureq::Error::BadUri("missing URI authority".to_string()))?;
        let origin_prefix = match authority.port_u16() {
            Some(port) => format!("{scheme}://{}:{port}", authority.host()),
            None => format!("{scheme}://{}", authority.host()),
        };
        let proxy_auth = if proxy.username().is_some() || proxy.password().is_some() {
            use base64::Engine;
            let user = proxy.username().unwrap_or_default();
            let pass = proxy.password().unwrap_or_default();
            let encoded =
                base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
            Some(format!("Proxy-Authorization: Basic {encoded}\r\n"))
        } else {
            None
        };
        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );
        Ok(Some(Either::B(Box::new(ForwardProxyTransport {
            inner,
            buffers,
            origin_prefix,
            proxy_auth,
            header_buf: Vec::new(),
            request_line_sent: false,
        }))))
    }
}

/// A ureq 3 connector that enforces a per-read idle timeout on every socket
/// read without imposing a cumulative body-duration ceiling.
///
/// In ureq 3, setting `timeout_recv_response` alongside `timeout_recv_body`
/// makes `CallTimings::next_timeout(Timeout::RecvBody)` check
/// `time_of(RecvResponse) + timeout_recv_response` on every body read, which
/// aborts actively streaming large downloads at the timeout boundary. Wrapping
/// the underlying transport directly applies a fresh per-read idle budget to
/// both header and body reads while still honoring any tighter global timeout.
struct ReadTimeoutConnector {
    timeout: Option<Duration>,
}

impl fmt::Debug for ReadTimeoutConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadTimeoutConnector")
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Transport wrapper that caps each `await_input` call to a per-read idle
/// duration while preserving any tighter deadline supplied by ureq.
struct ReadTimeoutTransport<In> {
    inner: In,
    timeout: Duration,
}

impl<In: fmt::Debug> fmt::Debug for ReadTimeoutTransport<In> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadTimeoutTransport")
            .field("timeout", &self.timeout)
            .field("inner", &self.inner)
            .finish()
    }
}

impl<In: Transport> Transport for ReadTimeoutTransport<In> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.inner.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let read_limit = ureq::unversioned::transport::time::Duration::from(self.timeout);
        let effective = if read_limit < timeout.after {
            NextTimeout {
                after: read_limit,
                reason: ureq::Timeout::RecvBody,
            }
        } else {
            timeout
        };
        self.inner.await_input(effective)
    }

    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

impl<In: Transport> Connector<In> for ReadTimeoutConnector {
    type Out = Either<In, ReadTimeoutTransport<In>>;

    fn connect(
        &self,
        _details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Ok(None);
        };
        match self.timeout {
            Some(timeout) => Ok(Some(Either::B(ReadTimeoutTransport {
                inner: transport,
                timeout,
            }))),
            None => Ok(Some(Either::A(transport))),
        }
    }
}

/// A ureq 3 connector that wraps HTTPS transports with a prebuilt
/// [`rustls::ClientConfig`] (trusting both the Mozilla roots and the OS CA store).
struct CroftRustlsConnector {
    config: Arc<rustls::ClientConfig>,
}

impl fmt::Debug for CroftRustlsConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CroftRustlsConnector").finish()
    }
}

struct CroftRustlsTransport {
    buffers: LazyBuffers,
    stream: rustls::StreamOwned<rustls::ClientConnection, TransportAdapter>,
}

impl fmt::Debug for CroftRustlsTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CroftRustlsTransport").finish()
    }
}

impl Transport for CroftRustlsTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let output = &self.buffers.output()[..amount];
        self.stream.write_all(output)?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let input = self.buffers.input_append_buf();
        let amount = self.stream.read(input)?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

impl<In: Transport> Connector<In> for CroftRustlsConnector {
    type Out = Either<In, CroftRustlsTransport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Err(ureq::Error::ConnectionFailed);
        };
        if !details.needs_tls() || transport.is_tls() {
            return Ok(Some(Either::A(transport)));
        }
        let host = details
            .uri
            .authority()
            .ok_or(ureq::Error::Tls("missing URI authority for TLS"))?
            .host();
        let name: ServerName<'static> = ServerName::try_from(host)
            .map_err(|_| ureq::Error::Tls("invalid DNS name for TLS"))?
            .to_owned();
        let conn = rustls::ClientConnection::new(Arc::clone(&self.config), name)?;
        let stream = rustls::StreamOwned {
            conn,
            sock: TransportAdapter::new(transport.boxed()),
        };
        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );
        Ok(Some(Either::B(CroftRustlsTransport { buffers, stream })))
    }
}

/// An agent builder for a request to `url`: through the proxy the environment
/// names for its scheme unless `no_proxy` exempts the host, and trusting the
/// platform CA store (or `SSL_CERT_FILE` / `SSL_CERT_DIR` when set) on top of
/// the Mozilla roots. Callers add their own timeouts and redirect policy.
pub fn builder(url: &str) -> AgentBuilder {
    let env = |key: &str| std::env::var(key).ok().filter(|v| !v.trim().is_empty());
    let proxy = proxy_for(url, &env).and_then(|p| ureq::Proxy::new(&p).ok());
    AgentBuilder::new(proxy, tls_config())
}

/// A GET of `url` on a [`builder`] agent with ureq's default timeouts.
pub fn get(url: &str) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
    builder(url).build().get(url)
}

/// A response body of at most `max` bytes, refused when it is longer rather
/// than cut short at the cap: a truncated archive or binary that is then
/// unpacked or run is worse than a failed download. A body over the cap is
/// an `io::ErrorKind::FileTooLarge` error naming the limit.
pub fn read_capped(reader: impl std::io::Read, max: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::FileTooLarge,
            format!("the download is larger than its {} limit", size_label(max)),
        ));
    }
    Ok(bytes)
}

/// Whether `e` is [`read_capped`]'s refusal of a body past its cap, for a
/// caller that words that refusal its own way.
pub fn too_large(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::FileTooLarge
}

/// The SHA-256 of `bytes`, as lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(bytes))
}

/// Whether `bytes` hash to `expected` (hex SHA-256, either case). An empty
/// or malformed expectation never matches: a gate that passes on a typo is
/// no gate. The one check every download croft verifies goes through.
pub fn sha256_matches(bytes: &[u8], expected: &str) -> bool {
    let expected = expected.trim().to_ascii_lowercase();
    expected.len() == 64 && sha256_hex(bytes) == expected
}

/// `max` in whole MiB when it is a whole number of them, else in bytes.
fn size_label(max: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    if max >= MIB && max.is_multiple_of(MIB) {
        format!("{} MiB", max / MIB)
    } else {
        format!("{max} bytes")
    }
}

/// The TLS handshake can fail during the first socket read. In that
/// case ureq wraps the same certificate error in an I/O error (#1033).
pub(crate) fn certificate_error(error: &ureq::Error) -> Option<&rustls::CertificateError> {
    let tls = match error {
        ureq::Error::Rustls(error) => error,
        ureq::Error::Io(io) => io.get_ref()?.downcast_ref::<rustls::Error>()?,
        _ => return None,
    };
    match tls {
        rustls::Error::InvalidCertificate(reason) => Some(reason),
        _ => None,
    }
}

/// Short error category without ever echoing the request URL (used when the
/// URL may hold substituted credentials or tokens).
pub fn error_kind(err: &ureq::Error) -> String {
    // Only static descriptions. Certificate subjects, resolved URLs
    // and substituted credentials must never land in the status line.
    if let Some(reason) = certificate_error(err) {
        use rustls::CertificateError::*;
        return String::from(match reason {
            UnknownIssuer => {
                "TLS certificate issuer is not trusted. Check the system CA store or SSL_CERT_FILE."
            }
            Expired | ExpiredContext { .. } => "TLS certificate expired",
            NotValidYet | NotValidYetContext { .. } => "TLS certificate is not yet valid",
            NotValidForName | NotValidForNameContext { .. } => {
                "TLS certificate does not match the requested host"
            }
            Revoked => "TLS certificate revoked",
            _ => "TLS certificate rejected",
        });
    }
    match err {
        ureq::Error::StatusCode(code) => format!("HTTP {code}"),
        ureq::Error::Http(_) => String::from("Invalid HTTP request"),
        ureq::Error::BadUri(_) => String::from("Invalid URL"),
        ureq::Error::Protocol(_) => String::from("Protocol error"),
        ureq::Error::Io(e) => format!("Connection failed: {}", e.kind()),
        ureq::Error::Timeout(_) => String::from("Timeout"),
        ureq::Error::HostNotFound => String::from("DNS Failed"),
        ureq::Error::RedirectFailed => String::from("Redirect failed"),
        ureq::Error::InvalidProxyUrl => String::from("Invalid proxy URL"),
        ureq::Error::ConnectionFailed => String::from("Connection failed"),
        ureq::Error::BodyExceedsLimit(_) => String::from("Body exceeds limit"),
        ureq::Error::TooManyRedirects => String::from("Too many redirects"),
        ureq::Error::Tls(s) => format!("TLS error: {s}"),
        ureq::Error::Pem(_) => String::from("TLS PEM error"),
        ureq::Error::Rustls(_) => String::from("TLS error"),
        ureq::Error::RequireHttpsOnly(_) => String::from("HTTPS required"),
        ureq::Error::LargeResponseHeader(_, _) => String::from("Response header too large"),
        ureq::Error::ConnectProxyFailed(_) => String::from("Proxy failed"),
        ureq::Error::TlsRequired => String::from("TLS required"),
        _ => String::from("Transport error"),
    }
}

/// Why a request failed, short enough for a status line: the HTTP status, or
/// the transport failure and its cause (DNS, refused, timeout, TLS), without
/// the URL ureq's own message opens with. A certificate nothing in the trust
/// store vouches for gets a pointer at the usual reason.
pub fn describe(err: &ureq::Error) -> String {
    const CERT_HINT: &str =
        " (behind a TLS-inspecting proxy? add its CA to the system store or SSL_CERT_FILE)";
    match err {
        ureq::Error::StatusCode(code) => format!("HTTP {code}"),
        ureq::Error::Rustls(e) => {
            let mut why = format!("TLS: {e}");
            if matches!(e, rustls::Error::InvalidCertificate(_)) {
                why.push_str(CERT_HINT);
            }
            why
        }
        ureq::Error::Io(e) => {
            let mut why = format!("io: {e}");
            let bad_cert = e
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<rustls::Error>())
                .is_some_and(|e| matches!(e, rustls::Error::InvalidCertificate(_)));
            if bad_cert {
                why.push_str(CERT_HINT);
            }
            why
        }
        ureq::Error::BadUri(_) => String::from("bad uri"),
        ureq::Error::RequireHttpsOnly(_) => String::from("https required"),
        other => other.to_string(),
    }
}

/// The client TLS config every request shares, built on first use.
pub(crate) fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    let config = CONFIG.get_or_init(|| {
        let native = rustls_native_certs::load_native_certs();
        for e in &native.errors {
            crate::lsp::log_file::log(&format!("net: reading the platform CA store: {e}"));
        }
        client_config(native.certs)
    });
    Arc::clone(config)
}

/// A client config trusting the Mozilla roots plus `platform`, the certificates
/// the OS store holds. The Mozilla roots stay so a machine whose store is
/// empty or unreadable still connects as it did before.
fn client_config(platform: Vec<CertificateDer<'static>>) -> Arc<rustls::ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring supports TLS 1.2 and 1.3")
            .with_root_certificates(root_store(platform))
            .with_no_client_auth(),
    )
}

/// The Mozilla roots plus `platform`, the roots [`client_config`] trusts.
fn root_store(platform: Vec<CertificateDer<'static>>) -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    roots.add_parsable_certificates(platform);
    roots
}

/// The proxy URL configured in the process environment for `url` (respecting
/// `https_proxy`, `http_proxy`, `all_proxy`, and `no_proxy` bypass rules).
pub(crate) fn proxy_for_url(url: &str) -> Option<String> {
    let env = |key: &str| std::env::var(key).ok().filter(|v| !v.trim().is_empty());
    proxy_for(url, &env)
}

/// The proxy for `url`, read from `env` as curl reads it: `https_proxy` for
/// https/wss and `http_proxy` for http/ws (either case), then `all_proxy`.
/// `None` when none is set, and for a host `no_proxy` exempts.
fn proxy_for(url: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    let keys = match url.scheme() {
        "https" | "wss" => ["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"],
        "http" | "ws" => ["http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"],
        _ => return None,
    };
    let proxy = keys.iter().find_map(|k| env(k))?;
    let no_proxy = env("no_proxy")
        .or_else(|| env("NO_PROXY"))
        .unwrap_or_default();
    (!bypasses(&url.host()?, &no_proxy)).then_some(proxy)
}

/// Whether `host` skips the proxy: loopback always (no proxy can reach it on
/// the user's behalf), otherwise when a `no_proxy` entry covers it: `*`, the
/// host or a parent domain (with or without a leading `.` or `*.`), an IP, or
/// a CIDR range holding it. Names are not resolved, as in curl.
fn bypasses(host: &url::Host<&str>, no_proxy: &str) -> bool {
    let (name, ip): (&str, Option<IpAddr>) = match *host {
        url::Host::Domain(d) => (d, None),
        url::Host::Ipv4(a) => ("", Some(a.into())),
        url::Host::Ipv6(a) => ("", Some(a.into())),
    };
    if name == "localhost" || ip.is_some_and(|ip| ip.is_loopback()) {
        return true;
    }
    let entries = no_proxy
        .split(',')
        .map(|e| e.trim().trim_matches(['[', ']']));
    entries.filter(|e| !e.is_empty()).any(|entry| {
        if entry == "*" {
            return true;
        }
        match (ip, entry.split_once('/')) {
            (Some(ip), Some((net, bits))) => in_cidr(ip, net, bits),
            (Some(ip), None) => entry.parse::<IpAddr>().is_ok_and(|e| e == ip),
            (None, _) => {
                let domain = entry.trim_start_matches('*').trim_start_matches('.');
                let domain = domain.to_ascii_lowercase();
                let sub = |p: &str| p.ends_with('.');
                !domain.is_empty()
                    && (name == domain || name.strip_suffix(&*domain).is_some_and(sub))
            }
        }
    })
}

/// Whether `ip` lies in the range `net`/`bits`.
fn in_cidr(ip: IpAddr, net: &str, bits: &str) -> bool {
    let (Ok(net), Ok(bits)) = (net.parse::<IpAddr>(), bits.parse::<u32>()) else {
        return false;
    };
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) if bits <= 32 => {
            let mask = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
            u32::from(a) & mask == u32::from(n) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(n)) if bits <= 128 => {
            let mask = u128::MAX.checked_shl(128 - bits).unwrap_or(0);
            u128::from(a) & mask == u128::from(n) & mask
        }
        _ => false,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    /// The checksum gate is the only thing between a download and an
    /// executable; it must reject a mismatch and accept the true digest.
    #[test]
    fn sha256_matches_only_the_true_digest() {
        let bytes = b"csvlens release bytes";
        // A well-formed digest that is NOT this input's: the real one is
        // computed below, and the two must differ for the test to mean
        // anything.
        let decoy = "8b0fa3ee6b2b3d3b0a0a4f3f6d2d7d5f1a4f0d6b3d5b1f0e3a4b7c2d9e8f1a0b";
        assert!(!sha256_matches(
            bytes,
            "0000000000000000000000000000000000000000000000000000000000000000"
        ));
        assert!(!sha256_matches(bytes, ""));
        let real = {
            use sha2::Digest;
            format!("{:x}", sha2::Sha256::digest(bytes))
        };
        assert_ne!(real, decoy, "the decoy is not this input's digest");
        assert!(sha256_matches(bytes, &real), "the true digest is accepted");
        assert!(
            sha256_matches(bytes, &real.to_uppercase()),
            "case does not matter"
        );
    }

    use super::*;
    use std::io::{Read, Write};
    use std::path::Path;

    /// The self-signed `localhost` certificate `croft web --tls` tests with.
    fn test_cert() -> Vec<CertificateDer<'static>> {
        use rustls::pki_types::pem::PemObject;
        let pem = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/testdata/cert.pem");
        CertificateDer::pem_file_iter(pem)
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// An HTTPS server on loopback whose certificate only [`test_cert`]
    /// vouches for, standing in for a TLS-inspecting proxy whose CA is in
    /// the platform store but not among the Mozilla roots. Answers every
    /// request with `ok`; returns its base URL.
    pub(crate) fn https_server() -> String {
        https_reply("ok")
    }

    /// Serve a model, event stream or webhook response using the same
    /// self-signed certificate. Consume POST data before closing the socket.
    pub(crate) fn https_reply(body: &'static str) -> String {
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/testdata");
        let config = crate::web::tls::load(&here.join("cert.pem"), &here.join("key.pem")).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for tcp in listener.incoming().flatten() {
                let Ok(mut plain) = crate::web::tls::terminate(tcp, Arc::clone(&config)) else {
                    continue;
                };
                std::thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut b = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") && plain.read(&mut b).unwrap_or(0) == 1 {
                        head.push(b[0]);
                    }
                    let length = String::from_utf8_lossy(&head)
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<u64>().ok())
                                .flatten()
                        })
                        .unwrap_or_default();
                    let _ = std::io::copy(
                        &mut Read::by_ref(&mut plain).take(length),
                        &mut std::io::sink(),
                    );
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = plain.write_all(reply.as_bytes());
                });
            }
        });
        format!("https://127.0.0.1:{port}/")
    }

    /// Run this one test with a private HOME and trust store. The shared
    /// TLS config is initialized once per process. Mutating the parent
    /// environment would affect unrelated requests in concurrent tests.
    pub(crate) fn with_test_ca(check: impl FnOnce()) {
        let thread = std::thread::current();
        let test = thread.name().unwrap();
        if std::env::var("CROFT_TLS_TEST").as_deref() == Ok(test) {
            check();
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let cert = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/testdata/cert.pem");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact",test])
            .env_clear()
            .env("CROFT_TLS_TEST",test)
            .env("HOME",home.path())
            .env("SSL_CERT_FILE",cert)
            // Loopback must stay direct even with a configured proxy.
            .env("HTTPS_PROXY","http://127.0.0.1:1")
            .output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn test_issuer_failure_in_http_files_does_not_echo_substituted_urls() {
        let request = crate::http_file::ResolvedRequest {
            method: "GET".into(),
            url: format!("{}private?token=sensitive", https_server()),
            headers: vec![],
            body: None,
        };
        let reason =
            crate::http_file::send(&request, Some(Duration::from_secs(5)), Default::default())
                .unwrap_err();
        assert!(
            reason.contains("issuer") && reason.contains("SSL_CERT_FILE"),
            "{reason}"
        );
        assert!(
            !reason.contains("127.0.0.1")
                && !reason.contains("private")
                && !reason.contains("sensitive")
        );
        let revoked = ureq::Error::Rustls(rustls::Error::InvalidCertificate(
            rustls::CertificateError::Revoked,
        ));
        assert_eq!(error_kind(&revoked), "TLS certificate revoked");
    }

    #[test]
    fn a_ca_from_the_platform_store_is_trusted_alongside_the_mozilla_roots() {
        let url = https_server();
        let with_platform = AgentBuilder::new(None, client_config(test_cert()));
        let mut resp = with_platform.build().get(&url).call().unwrap();
        let body = resp.body_mut().read_to_string();
        assert_eq!(body.unwrap(), "ok");
        // The Mozilla roots alone (ureq's own default) cannot place it, and
        // the reason names the certificate rather than vanishing.
        let without = AgentBuilder::new(None, client_config(Vec::new()));
        let err = without.build().get(&url).call().unwrap_err();
        let why = describe(&err);
        assert!(why.contains("UnknownIssuer"), "{why}");
        assert!(why.contains("SSL_CERT_FILE"), "{why}");
        assert!(!why.contains("127.0.0.1"), "no URL in the reason: {why}");
    }

    /// A PEM file from `src/net/testdata`: the chains the eMudhra test hosts
    /// served (leaf first, captured 20 October 2026), and the two roots those
    /// chains end at, which macOS's store still carries (#1912).
    fn testdata(name: &str) -> Vec<CertificateDer<'static>> {
        use rustls::pki_types::pem::PemObject;
        let pem = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/net/testdata")
            .join(name);
        CertificateDer::pem_file_iter(pem)
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Verify `host`'s chain against [`root_store`] at a time inside every
    /// fixture leaf's validity, so only trust decides the outcome.
    fn verify(platform: Vec<CertificateDer<'static>>, host: &str) -> Result<(), rustls::Error> {
        use rustls::client::danger::ServerCertVerifier;
        use rustls::pki_types::{ServerName, UnixTime};
        let chain = testdata(&format!("{host}.pem"));
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(root_store(platform)),
            provider,
        )
        .build()
        .unwrap();
        let now = UnixTime::since_unix_epoch(std::time::Duration::from_secs(1_792_800_000));
        let name = ServerName::try_from(host.to_string()).unwrap();
        verifier
            .verify_server_cert(&chain[0], &chain[1..], &name, &[], now)
            .map(|_| ())
    }

    #[test]
    fn a_compromised_emudhra_chain_is_refused_though_the_platform_trusts_its_root() {
        // One chain through emSign ECC Root CA - G3, one through the Sectigo
        // cross-sign under AAA Certificate Services.
        for host in [
            "dv-g3b-emudhra.we-have-a-problem.com",
            "dv-g3b-aaa-emudhra.we-have-a-problem.com",
        ] {
            let refused = verify(testdata("emudhra-roots.pem"), host);
            assert!(
                matches!(refused, Err(rustls::Error::InvalidCertificate(_))),
                "{host}: {refused:?}"
            );
        }
        // The same store and clock still accept an ordinary chain.
        verify(
            testdata("emudhra-roots.pem"),
            "emudhra.we-have-a-problem.com",
        )
        .unwrap();
    }

    #[test]
    fn the_mozilla_roots_no_longer_carry_the_distrusted_emsign_roots() {
        let subjects: Vec<String> = root_store(Vec::new())
            .roots
            .iter()
            .map(|anchor| String::from_utf8_lossy(anchor.subject.as_ref()).into_owned())
            .collect();
        for gone in [
            "emSign ECC Root CA - G3",
            "emSign ECC Root CA - C3",
            "emSign Root CA - C1",
        ] {
            assert!(!subjects.iter().any(|s| s.contains(gone)), "{gone}");
        }
        // A kept eMudhra root, so the match above can see these names at all.
        assert!(subjects.iter().any(|s| s.contains("emSign Root CA - G1")));
    }

    #[test]
    fn the_proxy_follows_the_scheme_and_no_proxy() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| pairs.iter().find(|p| p.0 == k).map(|p| p.1.to_string())
        };
        const NO_PROXY: &str = "internal.corp, .lan,*.svc.local,10.0.0.0/8,192.168.1.7,[fd00::1]";
        let corp = env(&[
            ("HTTPS_PROXY", "http://gw:8080"),
            ("http_proxy", "http://plain:3128"),
            ("NO_PROXY", NO_PROXY),
        ]);
        let proxy = |url: &str| proxy_for(url, &corp).unwrap_or_default();
        assert_eq!(proxy("https://github.com/x"), "http://gw:8080");
        assert_eq!(
            proxy("wss://app.croft.software/ws/machine"),
            "http://gw:8080"
        );
        assert_eq!(proxy("http://example.com/"), "http://plain:3128");
        assert_eq!(proxy("ws://example.com/ws"), "http://plain:3128");
        assert_eq!(proxy("wss://internal.corp/ws"), "");
        assert_eq!(proxy("ws://127.0.0.1:8080/ws"), "");
        for exempt in [
            "https://internal.corp/",
            "https://git.internal.corp/",
            "https://nas.lan/",
            "https://api.svc.local/",
            "https://10.20.30.40/",
            "https://192.168.1.7:8443/",
            "https://[fd00::1]/",
            "http://localhost:3000/",
            "http://127.0.0.1:8080/",
            "http://[::1]/",
        ] {
            assert_eq!(proxy(exempt), "", "{exempt}");
        }
        // A suffix or a range only matches on its boundary.
        for outside in [
            "https://notinternal.corp/",
            "https://192.168.1.8/",
            "https://11.0.0.1/",
        ] {
            assert_eq!(proxy(outside), "http://gw:8080", "{outside}");
        }
        // all_proxy is the fallback, `*` exempts every host, and with nothing
        // set there is no proxy.
        let all = env(&[("ALL_PROXY", "http://all:1")]);
        assert_eq!(
            proxy_for("https://a.b/", &all).as_deref(),
            Some("http://all:1")
        );
        let star = env(&[("https_proxy", "http://gw:1"), ("no_proxy", "*")]);
        assert_eq!(proxy_for("https://a.b/", &star), None);
        assert_eq!(proxy_for("https://a.b/", &env(&[])), None);
    }

    /// A body at the cap is read whole; one byte over is refused, never cut
    /// short to the cap and handed on as if it were the whole download.
    #[test]
    fn a_body_over_the_cap_is_refused_not_truncated() {
        let at_cap = read_capped(&[7u8; 16][..], 16).unwrap();
        assert_eq!(at_cap, vec![7u8; 16]);
        assert_eq!(read_capped(&[][..], 16).unwrap(), Vec::<u8>::new());

        let over = read_capped(&[7u8; 17][..], 16).unwrap_err();
        assert_eq!(over.kind(), std::io::ErrorKind::FileTooLarge);
        assert_eq!(
            over.to_string(),
            "the download is larger than its 16 bytes limit"
        );
        let mib = 1024 * 1024;
        let over = read_capped(std::io::repeat(0).take(mib + 1), mib).unwrap_err();
        assert_eq!(
            over.to_string(),
            "the download is larger than its 1 MiB limit"
        );
    }

    #[test]
    fn http_targets_use_forward_proxy_with_absolute_form_uri() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            let (mut tcp, _) = listener.accept().unwrap();
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && tcp.read(&mut b).unwrap_or(0) == 1 {
                head.push(b[0]);
            }
            let req = String::from_utf8_lossy(&head).into_owned();
            let _ = tx.send(req.clone());
            let reply = if req.starts_with("CONNECT ") {
                "HTTP/1.1 405 Method Not Allowed\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            } else {
                "HTTP/1.1 200 OK\r\ncontent-length: 12\r\nconnection: close\r\n\r\nforwarded-ok"
            };
            let _ = tcp.write_all(reply.as_bytes());
        });

        let proxy = ureq::Proxy::new(&format!("http://alice:secret@127.0.0.1:{port}")).unwrap();
        let agent = AgentBuilder::new(Some(proxy), client_config(Vec::new())).build();
        let mut resp = agent
            .get("http://example.invalid:8080/hello?x=1")
            .call()
            .unwrap();
        assert_eq!(resp.body_mut().read_to_string().unwrap(), "forwarded-ok");

        let received = rx.recv().unwrap();
        assert!(
            received.starts_with("GET http://example.invalid:8080/hello?x=1 HTTP/1.1\r\n"),
            "expected absolute-form forward-proxy request, got:\n{received}"
        );
        assert!(
            received.contains("Proxy-Authorization: Basic YWxpY2U6c2VjcmV0\r\n"),
            "missing Proxy-Authorization header:\n{received}"
        );
    }

    #[test]
    fn https_proxy_tunnel_still_authenticates_origin_tls() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/testdata");
        let tls_cfg = crate::web::tls::load(&here.join("cert.pem"), &here.join("key.pem")).unwrap();

        // 1. Legitimate HTTPS CONNECT proxy forwarding to an HTTPS origin:
        //    both proxy TLS and nested origin TLS must succeed.
        let origin_url = https_server();
        let origin_port: u16 = origin_url
            .trim_start_matches("https://127.0.0.1:")
            .trim_end_matches('/')
            .parse()
            .unwrap();
        let proxy_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_port = proxy_listener.local_addr().unwrap().port();
        let cfg_clone = Arc::clone(&tls_cfg);
        std::thread::spawn(move || {
            let (tcp, _) = proxy_listener.accept().unwrap();
            let mut proxy_tls = crate::web::tls::terminate(tcp, cfg_clone).unwrap();
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && proxy_tls.read(&mut b).unwrap_or(0) == 1 {
                head.push(b[0]);
            }
            let req = String::from_utf8_lossy(&head);
            assert!(
                req.starts_with(&format!("CONNECT 127.0.0.1:{origin_port} HTTP/1.1\r\n")),
                "unexpected proxy request: {req}"
            );
            proxy_tls
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .unwrap();
            proxy_tls.flush().unwrap();

            // Relay bidirectionally between proxy_tls and the HTTPS origin.
            let mut origin = std::net::TcpStream::connect(("127.0.0.1", origin_port)).unwrap();
            let _ = origin.set_read_timeout(Some(Duration::from_millis(50)));
            let _ = proxy_tls.set_read_timeout(Some(Duration::from_millis(50)));
            let mut buf = [0u8; 4096];
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                match proxy_tls.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if origin.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                    Err(_) => {}
                }
                match origin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if proxy_tls.write_all(&buf[..n]).is_err() {
                            break;
                        }
                        let _ = proxy_tls.flush();
                    }
                    Err(_) => {}
                }
            }
        });

        let proxy = ureq::Proxy::new(&format!("https://127.0.0.1:{proxy_port}")).unwrap();
        let agent = AgentBuilder::new(Some(proxy), client_config(test_cert())).build();
        let mut resp = agent.get(&origin_url).call().unwrap();
        assert_eq!(resp.body_mut().read_to_string().unwrap(), "ok");

        // 2. Malicious HTTPS proxy that answers CONNECT 200 and then serves a
        //    plaintext HTTP response instead of negotiating origin TLS must be
        //    rejected (proving origin TLS is enforced inside proxy TLS).
        let mitm_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mitm_port = mitm_listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (tcp, _) = mitm_listener.accept().unwrap();
            let mut proxy_tls = crate::web::tls::terminate(tcp, tls_cfg).unwrap();
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && proxy_tls.read(&mut b).unwrap_or(0) == 1 {
                head.push(b[0]);
            }
            let _ = proxy_tls.write_all(
                b"HTTP/1.1 200 Connection Established\r\n\r\n\
                  HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\npwned",
            );
            let _ = proxy_tls.flush();
        });

        let mitm_proxy = ureq::Proxy::new(&format!("https://127.0.0.1:{mitm_port}")).unwrap();
        let mitm_agent = AgentBuilder::new(Some(mitm_proxy), client_config(test_cert())).build();
        let err = mitm_agent
            .get("https://origin.invalid/")
            .call()
            .expect_err("plaintext origin response over HTTPS proxy must fail TLS");
        assert!(
            matches!(
                err,
                ureq::Error::Rustls(_) | ureq::Error::Io(_) | ureq::Error::Tls(_)
            ),
            "expected TLS error from unauthenticated origin, got: {err:?}"
        );
    }

    /// `timeout_read` must act as a per-read idle timeout: a streaming body
    /// whose total transfer exceeds `timeout_read` still completes as long as
    /// each chunk arrives within the read budget, while a peer that stalls
    /// before headers or mid-body times out.
    #[test]
    fn timeout_read_allows_active_streams_and_aborts_stalls() {
        use std::net::TcpListener;

        // 1. Active slow stream: 6 chunks * 120ms = 720ms total > 350ms read timeout.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = [0u8; 512];
            let _ = s.read(&mut req);
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: 24\r\n\r\n");
            let _ = s.flush();
            for _ in 0..6 {
                std::thread::sleep(Duration::from_millis(120));
                if s.write_all(b"abcd").is_err() {
                    break;
                }
                let _ = s.flush();
            }
        });
        let url = format!("http://{addr}/stream");
        let resp = builder(&url)
            .timeout_read(Duration::from_millis(350))
            .build()
            .get(&url)
            .call()
            .expect("headers arrive immediately");
        let mut body = Vec::new();
        resp.into_body()
            .into_reader()
            .read_to_end(&mut body)
            .expect("active slow stream must not abort past timeout_read");
        assert_eq!(body, b"abcd".repeat(6));

        // 2. Mid-body stall > timeout_read must time out.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = [0u8; 512];
            let _ = s.read(&mut req);
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npart");
            let _ = s.flush();
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
        });
        let url = format!("http://{addr}/stall-body");
        let resp = builder(&url)
            .timeout_read(Duration::from_millis(200))
            .build()
            .get(&url)
            .call()
            .expect("headers arrive immediately");
        let mut buf = Vec::new();
        let err = resp
            .into_body()
            .into_reader()
            .read_to_end(&mut buf)
            .expect_err("stalled body must time out");
        let _ = done_tx.send(());
        assert!(
            err.to_string().contains("timeout"),
            "expected timeout error, got: {err}"
        );

        // 3. Silent peer stalling before response headers must time out.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = [0u8; 512];
            let _ = s.read(&mut req);
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
        });
        let url = format!("http://{addr}/stall-headers");
        let err = builder(&url)
            .timeout_read(Duration::from_millis(200))
            .build()
            .get(&url)
            .call()
            .expect_err("silent peer before headers must time out");
        let _ = done_tx.send(());
        assert!(
            matches!(err, ureq::Error::Timeout(_)),
            "expected ureq::Error::Timeout, got: {err:?}"
        );
    }
}

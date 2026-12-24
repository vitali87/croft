//! Interruptible TCP for a single .http request (#1086). ureq's TCP
//! transport owns its socket privately. Keeping a weak handle here lets
//! Esc wake a blocked read or write even when the user disabled timeouts.
//! Both direct connections and proxy connections pass this layer below TLS.

use super::{Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport};
use socket2::{Domain, Protocol, Socket, Type};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

#[derive(Debug, Default)]
struct State {
    cancelled: bool,
    socket: Weak<Socket>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RequestCancel(Arc<Mutex<State>>);

impl RequestCancel {
    pub(crate) fn cancel(&self) {
        let mut state = self.0.lock().unwrap();
        state.cancelled = true;
        if let Some(socket) = state.socket.upgrade() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    // One active socket at a time. A redirect or an address retry must
    // never escape a cancellation that raced name resolution or connect.
    fn register(&self, socket: &Arc<Socket>) -> Result<(), ureq::Error> {
        let mut state = self.0.lock().unwrap();
        if state.cancelled {
            return Err(ureq::Error::ConnectionFailed);
        }
        state.socket = Arc::downgrade(socket);
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct CancelConnector(pub(super) Option<RequestCancel>);

impl<In: Transport> Connector<In> for CancelConnector {
    type Out = Either<In, CancelSocket>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(cancel) = &self.0 else {
            return Ok(chained.map(Either::A));
        };
        if let Some(transport) = chained {
            return Ok(Some(Either::A(transport)));
        }

        let started = Instant::now();
        let mut last = ureq::Error::ConnectionFailed;
        for (i, addr) in details.addrs.iter().enumerate() {
            let socket = Arc::new(Socket::new(
                Domain::for_address(*addr),
                Type::STREAM,
                Some(Protocol::TCP),
            )?);
            cancel.register(&socket)?;
            let result = if details.timeout.after.is_not_happening() {
                socket.connect(&(*addr).into())
            } else {
                // Share the remaining budget across e.g. IPv6 and IPv4.
                let remaining = details.timeout.after.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    return Err(ureq::Error::Timeout(details.timeout.reason));
                }
                let share = remaining / (details.addrs.len() - i) as u32;
                socket.connect_timeout(&(*addr).into(), share.max(Duration::from_millis(1)))
            };
            if let Err(err) = result {
                last = socket_error(err, details.timeout);
                continue;
            }
            cancel.register(&socket)?;
            let config = details.config;
            socket.set_tcp_nodelay(config.no_delay())?;
            let buffers = LazyBuffers::new(config.input_buffer_size(), config.output_buffer_size());
            return Ok(Some(Either::B(CancelSocket { socket, buffers })));
        }
        Err(last)
    }
}

fn socket_error(err: io::Error, timeout: NextTimeout) -> ureq::Error {
    match err.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => ureq::Error::Timeout(timeout.reason),
        _ => err.into(),
    }
}

#[derive(Debug)]
pub(super) struct CancelSocket {
    socket: Arc<Socket>,
    buffers: LazyBuffers,
}

impl Transport for CancelSocket {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.socket
            .set_write_timeout(timeout.not_zero().map(|t| *t))?;
        self.socket
            .as_ref()
            .write_all(&self.buffers.output()[..amount])
            .map_err(|e| socket_error(e, timeout))
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.socket
            .set_read_timeout(timeout.not_zero().map(|t| *t))?;
        let amount = self
            .socket
            .as_ref()
            .read(self.buffers.input_append_buf())
            .map_err(|e| socket_error(e, timeout))?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        // Single-request agent. Never pool a socket across redirects.
        false
    }
}

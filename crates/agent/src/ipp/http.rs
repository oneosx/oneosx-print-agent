//! Minimal HTTP/1.1 client for IPP: one `POST` per connection
//! (`Connection: close`), over TCP, TLS with a pinned certificate or a Unix
//! domain socket (local CUPS), with a single deadline covering connect,
//! upload and response.
//!
//! Error messages never contain the printer address: job errors are visible
//! over HTTP, addresses only over IPC.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};

use super::{IppTarget, tls};
use crate::error::{AgentError, ErrorCode};

pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Probe, job state and other small requests.
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// `Print-Job`, including rendering while the upload streams.
pub(super) const PRINT_TIMEOUT: Duration = Duration::from_secs(600);

const MAX_HEADER_BYTES: usize = 64 * 1024;
/// `media-col-database` of a large office printer is a few hundred KiB.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Request bodies of unknown length are sent in chunks of this size.
const CHUNK_BYTES: usize = 64 * 1024;

/// The host part of a URI or `Host` header; IPv6 literals get brackets.
pub(super) fn authority(host: &str, port: u16) -> String {
    let host = bare_host(host);
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn bare_host(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
}

/// A request body: in memory with a known length, or produced while it is
/// sent (chunked transfer encoding).
pub(super) enum Body<'a> {
    Bytes(&'a [u8]),
    Stream(&'a mut dyn FnMut(&mut BodyWriter<'_>) -> Result<(), AgentError>),
}

/// An open connection to a printer.
pub(super) struct Connection {
    stream: Stream,
    deadline: Instant,
    timeout: Duration,
    pin: Option<String>,
    host: String,
    path: String,
}

enum Stream {
    Plain(TimedStream),
    Tls(Box<StreamOwned<ClientConnection, TimedStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

enum Socket {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(UnixStream),
}

impl Socket {
    fn set_read_timeout(&self, timeout: Duration) -> io::Result<()> {
        shut_down_is_fine(match self {
            Socket::Tcp(s) => s.set_read_timeout(Some(timeout)),
            #[cfg(unix)]
            Socket::Unix(s) => s.set_read_timeout(Some(timeout)),
        })
    }

    fn set_write_timeout(&self, timeout: Duration) -> io::Result<()> {
        shut_down_is_fine(match self {
            Socket::Tcp(s) => s.set_write_timeout(Some(timeout)),
            #[cfg(unix)]
            Socket::Unix(s) => s.set_write_timeout(Some(timeout)),
        })
    }
}

/// macOS refuses socket options with `EINVAL` once the peer closed the
/// connection (CUPS does right after answering). Reads then return the
/// buffered answer and end of stream without blocking, and writes fail, so
/// the missing timeout cannot stall anything.
fn shut_down_is_fine(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(err) if err.kind() == io::ErrorKind::InvalidInput => Ok(()),
        other => other,
    }
}

/// A socket whose every read and write is bounded by one deadline.
struct TimedStream {
    socket: Socket,
    deadline: Instant,
}

impl TimedStream {
    fn remaining(&self) -> io::Result<Duration> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Err(io::Error::new(io::ErrorKind::TimedOut, "deadline reached"))
        } else {
            Ok(remaining)
        }
    }
}

impl Read for TimedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.remaining()?;
        self.socket.set_read_timeout(remaining)?;
        match &mut self.socket {
            Socket::Tcp(s) => s.read(buf),
            #[cfg(unix)]
            Socket::Unix(s) => s.read(buf),
        }
    }
}

impl Write for TimedStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let remaining = self.remaining()?;
        self.socket.set_write_timeout(remaining)?;
        match &mut self.socket {
            Socket::Tcp(s) => s.write(buf),
            #[cfg(unix)]
            Socket::Unix(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.socket {
            Socket::Tcp(s) => s.flush(),
            #[cfg(unix)]
            Socket::Unix(s) => s.flush(),
        }
    }
}

impl Connection {
    /// Connects (and for `ipps` completes the TLS handshake, checking the
    /// pin). `timeout` bounds the whole exchange.
    ///
    /// Errors: `connect_failed`, `connect_timeout`, `tls_pin_mismatch`.
    pub(super) fn open(target: &IppTarget, timeout: Duration) -> Result<Self, AgentError> {
        let start = Instant::now();
        let deadline = start + timeout;
        let host = bare_host(&target.host);
        let socket = match &target.socket {
            Some(path) => connect_unix(path)?,
            None => {
                let tcp = connect(host, target.port, deadline.min(start + CONNECT_TIMEOUT))?;
                // Small IPP requests are latency-bound; the body is written
                // in large blocks anyway.
                tcp.set_nodelay(true).map_err(connect_failed)?;
                Socket::Tcp(tcp)
            }
        };
        let plain = TimedStream { socket, deadline };
        let (stream, pin) = if target.tls {
            let (stream, pin) = handshake(host, target.pin.clone(), plain)?;
            (Stream::Tls(Box::new(stream)), Some(pin))
        } else {
            (Stream::Plain(plain), None)
        };
        let path = if target.path.starts_with('/') {
            target.path.clone()
        } else {
            format!("/{}", target.path)
        };
        Ok(Self {
            stream,
            deadline,
            timeout,
            pin,
            host: authority(&target.host, target.port),
            path,
        })
    }

    /// SHA-256 of the certificate the printer presented (`ipps` only).
    pub(super) fn pin(&self) -> Option<&str> {
        self.pin.as_deref()
    }

    /// Sends `ipp` (the encoded IPP message) followed by `body`, and returns
    /// the response body of a `200 OK`.
    ///
    /// Errors: `connect_failed` (connection lost, malformed response),
    /// `connect_timeout` (no answer before the deadline), `write_failed`,
    /// `ipp_rejected` (HTTP error status), or whatever a streamed body
    /// returns.
    pub(super) fn post(mut self, ipp: &[u8], body: Body<'_>) -> Result<Vec<u8>, AgentError> {
        let sent = self.send(ipp, body);
        match sent {
            Ok(()) => self.receive(),
            Err(SendError::Body(err)) => Err(err),
            // The printer may refuse a request before reading all of it and
            // close the connection; its answer explains why.
            Err(SendError::Io(err)) => match self.receive() {
                Ok(response) => Ok(response),
                Err(response_err) if response_err.code == ErrorCode::IppRejected => {
                    Err(response_err)
                }
                Err(_) => Err(self.write_failed(&err)),
            },
        }
    }

    fn send(&mut self, ipp: &[u8], body: Body<'_>) -> Result<(), SendError> {
        let mut head = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/ipp\r\nUser-Agent: {}/{}\r\nConnection: close\r\n",
            self.path,
            self.host,
            crate::SERVICE_NAME,
            crate::VERSION
        );
        match body {
            Body::Bytes(data) => {
                head.push_str(&format!(
                    "Content-Length: {}\r\n\r\n",
                    ipp.len() + data.len()
                ));
                let mut message =
                    Vec::with_capacity(head.len() + ipp.len() + data.len().min(CHUNK_BYTES));
                message.extend_from_slice(head.as_bytes());
                message.extend_from_slice(ipp);
                self.stream.write_all(&message)?;
                for chunk in data.chunks(CHUNK_BYTES) {
                    self.stream.write_all(chunk)?;
                }
            }
            Body::Stream(produce) => {
                head.push_str("Transfer-Encoding: chunked\r\n\r\n");
                self.stream.write_all(head.as_bytes())?;
                let mut writer = BodyWriter {
                    stream: &mut self.stream,
                    buffer: Vec::with_capacity(CHUNK_BYTES + 32),
                    error: None,
                };
                let produced = writer.write(ipp).and_then(|()| produce(&mut writer));
                if let Some(err) = writer.error.take() {
                    return Err(SendError::Io(err));
                }
                produced.map_err(SendError::Body)?;
                writer.flush_chunk()?;
                // The last chunk tells the printer the document is complete;
                // it is only sent once everything was produced.
                self.stream.write_all(b"0\r\n\r\n")?;
            }
        }
        self.stream.flush()?;
        Ok(())
    }

    fn receive(&mut self) -> Result<Vec<u8>, AgentError> {
        let timeout = self.timeout;
        let mut input = Input {
            stream: &mut self.stream,
            buf: Vec::with_capacity(8 * 1024),
            pos: 0,
        };
        loop {
            let head_len = input.read_head().map_err(|e| read_failed(timeout, &e))?;
            let mut headers = [httparse::EMPTY_HEADER; 64];
            let mut response = httparse::Response::new(&mut headers);
            let parsed = response
                .parse(&input.buf[input.pos..input.pos + head_len])
                .map_err(|e| malformed(&format!("invalid HTTP response: {e}")))?;
            if !parsed.is_complete() {
                return Err(malformed("invalid HTTP response header"));
            }
            let code = response.code.unwrap_or(0);
            let reason = response.reason.unwrap_or("").to_owned();
            let framing = Framing::from_headers(response.headers)?;
            input.pos += head_len;
            if (100..200).contains(&code) {
                continue; // 100 Continue and other interim responses
            }
            if code != 200 {
                return Err(http_status_error(code, &reason));
            }
            return input
                .read_body(framing)
                .map_err(|e| read_failed(timeout, &e));
        }
    }

    fn write_failed(&self, err: &io::Error) -> AgentError {
        let message = if is_timeout(err) || Instant::now() >= self.deadline {
            format!(
                "sending to the printer did not finish within {} s",
                self.timeout.as_secs()
            )
        } else {
            format!("sending to the printer failed: {err}")
        };
        AgentError::new(ErrorCode::WriteFailed, message)
    }
}

fn read_failed(timeout: Duration, err: &BodyError) -> AgentError {
    match err {
        BodyError::Io(err) if is_timeout(err) => AgentError::new(
            ErrorCode::ConnectTimeout,
            format!("the printer did not answer within {} s", timeout.as_secs()),
        ),
        BodyError::Io(err) if err.kind() == io::ErrorKind::UnexpectedEof => {
            malformed("the printer closed the connection before answering")
        }
        BodyError::Io(err) => AgentError::new(
            ErrorCode::ConnectFailed,
            format!("reading the printer's answer failed: {err}"),
        ),
        BodyError::Malformed(message) => malformed(message),
        BodyError::TooLarge => malformed("the printer's answer is too large"),
    }
}

enum SendError {
    Io(io::Error),
    /// The body producer failed (rendering, invalid document).
    Body(AgentError),
}

impl From<io::Error> for SendError {
    fn from(err: io::Error) -> Self {
        SendError::Io(err)
    }
}

/// Receives a streamed request body and sends it in chunks.
pub(super) struct BodyWriter<'a> {
    stream: &'a mut Stream,
    buffer: Vec<u8>,
    /// First transport error; producers see a `write_failed` error.
    error: Option<io::Error>,
}

impl BodyWriter<'_> {
    /// Errors: `write_failed`. The connection's own error decides the final
    /// result; producers should just propagate it.
    pub(super) fn write(&mut self, mut data: &[u8]) -> Result<(), AgentError> {
        if self.error.is_some() {
            return Err(sending_failed());
        }
        while !data.is_empty() {
            let room = CHUNK_BYTES - self.buffer.len();
            let (head, tail) = data.split_at(room.min(data.len()));
            self.buffer.extend_from_slice(head);
            data = tail;
            if self.buffer.len() == CHUNK_BYTES
                && let Err(err) = self.flush_chunk()
            {
                self.error = Some(err);
                return Err(sending_failed());
            }
        }
        Ok(())
    }

    fn flush_chunk(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let size = format!("{:X}\r\n", self.buffer.len());
        self.buffer.extend_from_slice(b"\r\n");
        self.stream.write_all(size.as_bytes())?;
        self.stream.write_all(&self.buffer)?;
        self.buffer.clear();
        Ok(())
    }
}

fn sending_failed() -> AgentError {
    AgentError::new(ErrorCode::WriteFailed, "sending to the printer failed")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    Chunked,
    Length(usize),
    UntilClose,
}

impl Framing {
    fn from_headers(headers: &[httparse::Header<'_>]) -> Result<Self, AgentError> {
        let mut framing = Framing::UntilClose;
        for header in headers {
            if header.name.eq_ignore_ascii_case("transfer-encoding") {
                let value = String::from_utf8_lossy(header.value);
                if value
                    .rsplit(',')
                    .next()
                    .is_some_and(|last| last.trim().eq_ignore_ascii_case("chunked"))
                {
                    return Ok(Framing::Chunked);
                }
            } else if header.name.eq_ignore_ascii_case("content-length") {
                let length = std::str::from_utf8(header.value)
                    .ok()
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .ok_or_else(|| malformed("invalid Content-Length in the printer's answer"))?;
                if length > MAX_BODY_BYTES {
                    return Err(malformed("the printer's answer is too large"));
                }
                framing = Framing::Length(length);
            }
        }
        Ok(framing)
    }
}

enum BodyError {
    Io(io::Error),
    Malformed(&'static str),
    TooLarge,
}

impl From<io::Error> for BodyError {
    fn from(err: io::Error) -> Self {
        BodyError::Io(err)
    }
}

/// Buffered response reader: `buf[pos..]` is read but not yet consumed.
struct Input<'a, R: Read> {
    stream: &'a mut R,
    buf: Vec<u8>,
    pos: usize,
}

impl<R: Read> Input<'_, R> {
    /// Reads more data; `Ok(false)` at end of stream.
    fn fill(&mut self) -> Result<bool, BodyError> {
        if self.pos > 0 && self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
        let mut chunk = [0u8; 8 * 1024];
        let read = match self.stream.read(&mut chunk) {
            Ok(n) => n,
            // TLS peers that close without close_notify: treat as the end.
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => 0,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => return Ok(true),
            Err(err) => return Err(err.into()),
        };
        self.buf.extend_from_slice(&chunk[..read]);
        Ok(read > 0)
    }

    fn available(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    /// Length of the response head (status line and headers, including the
    /// blank line) at `pos`.
    fn read_head(&mut self) -> Result<usize, BodyError> {
        let mut searched: usize = 0;
        loop {
            let available = self.available();
            let from = searched.saturating_sub(3);
            if let Some(index) = available[from..].windows(4).position(|w| w == b"\r\n\r\n") {
                return Ok(from + index + 4);
            }
            searched = available.len();
            if searched > MAX_HEADER_BYTES {
                return Err(BodyError::Malformed(
                    "the printer's HTTP header is too large",
                ));
            }
            if !self.fill()? {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
        }
    }

    /// One CRLF-terminated line (without the CRLF), consumed.
    fn read_line(&mut self) -> Result<Vec<u8>, BodyError> {
        loop {
            if let Some(index) = self.available().windows(2).position(|w| w == b"\r\n") {
                let line = self.available()[..index].to_vec();
                self.pos += index + 2;
                return Ok(line);
            }
            if self.available().len() > 1024 {
                return Err(BodyError::Malformed(
                    "invalid chunk header in the printer's answer",
                ));
            }
            if !self.fill()? {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
        }
    }

    /// Appends exactly `len` bytes to `out`.
    fn read_exact_into(&mut self, mut len: usize, out: &mut Vec<u8>) -> Result<(), BodyError> {
        while len > 0 {
            if self.available().is_empty() && !self.fill()? {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            let take = len.min(self.available().len());
            out.extend_from_slice(&self.available()[..take]);
            self.pos += take;
            len -= take;
        }
        Ok(())
    }

    fn read_body(&mut self, framing: Framing) -> Result<Vec<u8>, BodyError> {
        let mut body = Vec::new();
        match framing {
            Framing::Length(len) => self.read_exact_into(len, &mut body)?,
            Framing::UntilClose => loop {
                body.extend_from_slice(self.available());
                self.pos = self.buf.len();
                if body.len() > MAX_BODY_BYTES {
                    return Err(BodyError::TooLarge);
                }
                if !self.fill()? {
                    break;
                }
            },
            Framing::Chunked => loop {
                let line = self.read_line()?;
                let size_text = line.split(|b| *b == b';').next().unwrap_or(&[]);
                let size = std::str::from_utf8(size_text)
                    .ok()
                    .and_then(|s| usize::from_str_radix(s.trim(), 16).ok())
                    .ok_or(BodyError::Malformed(
                        "invalid chunk size in the printer's answer",
                    ))?;
                if size == 0 {
                    // Trailer fields up to the blank line.
                    while !self.read_line()?.is_empty() {}
                    break;
                }
                if body.len().saturating_add(size) > MAX_BODY_BYTES {
                    return Err(BodyError::TooLarge);
                }
                self.read_exact_into(size, &mut body)?;
                if !self.read_line()?.is_empty() {
                    return Err(BodyError::Malformed(
                        "invalid chunk terminator in the printer's answer",
                    ));
                }
            },
        }
        Ok(body)
    }
}

fn http_status_error(code: u16, reason: &str) -> AgentError {
    let message = match code {
        401 | 403 => format!("the printer requires authentication (HTTP {code})"),
        426 => "the printer requires an encrypted connection; add it as ipps".to_owned(),
        404 => "the printer has no IPP service at this path (HTTP 404)".to_owned(),
        _ => format!("the printer answered HTTP {code} {reason}")
            .trim_end()
            .to_owned(),
    };
    AgentError::new(ErrorCode::IppRejected, message)
}

fn malformed(message: &str) -> AgentError {
    AgentError::new(ErrorCode::ConnectFailed, message)
}

fn connect_failed(err: io::Error) -> AgentError {
    AgentError::new(
        ErrorCode::ConnectFailed,
        format!("cannot connect to the printer: {err}"),
    )
}

fn is_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

/// Connects to a local Unix domain socket; a local connect does not wait.
#[cfg(unix)]
fn connect_unix(path: &Path) -> Result<Socket, AgentError> {
    UnixStream::connect(path)
        .map(Socket::Unix)
        .map_err(connect_failed)
}

#[cfg(not(unix))]
fn connect_unix(_path: &Path) -> Result<Socket, AgentError> {
    Err(AgentError::new(
        ErrorCode::ConnectFailed,
        "Unix domain sockets are not available on this system",
    ))
}

/// Tries every resolved address until `deadline`.
fn connect(host: &str, port: u16, deadline: Instant) -> Result<TcpStream, AgentError> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|err| {
            AgentError::new(
                ErrorCode::ConnectFailed,
                format!("cannot resolve the printer address: {err}"),
            )
        })?
        .collect();
    if addrs.is_empty() {
        return Err(AgentError::new(
            ErrorCode::ConnectFailed,
            "the printer address did not resolve to any IP address",
        ));
    }
    let mut last_error = None;
    for addr in &addrs {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(addr, remaining) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_error = Some(err),
        }
    }
    Err(match last_error {
        Some(err) if !is_timeout(&err) => connect_failed(err),
        _ => AgentError::new(
            ErrorCode::ConnectTimeout,
            format!(
                "the printer did not accept a connection within {} s",
                CONNECT_TIMEOUT.as_secs()
            ),
        ),
    })
}

/// Completes the TLS handshake; returns the stream and the observed pin.
fn handshake(
    host: &str,
    expected_pin: Option<String>,
    mut socket: TimedStream,
) -> Result<(StreamOwned<ClientConnection, TimedStream>, String), AgentError> {
    let tls_failed = |err: &dyn std::fmt::Display| {
        AgentError::new(
            ErrorCode::ConnectFailed,
            format!("TLS handshake with the printer failed: {err}"),
        )
    };
    // SNI only for DNS names; names rustls refuses (underscores, mDNS
    // oddities) still connect, without SNI, since the name is not verified.
    let (server_name, sni) = match ServerName::try_from(host.to_owned()) {
        Ok(name) => (name, true),
        Err(_) => (ServerName::from(std::net::Ipv4Addr::UNSPECIFIED), false),
    };
    let (config, verifier) = tls::client_config(expected_pin, sni).map_err(|e| tls_failed(&e))?;
    let mut connection =
        ClientConnection::new(Arc::clone(&config), server_name).map_err(|e| tls_failed(&e))?;
    while connection.is_handshaking() {
        if let Err(err) = connection.complete_io(&mut socket) {
            let observed = verifier.observed();
            if observed.mismatch {
                return Err(AgentError::new(
                    ErrorCode::TlsPinMismatch,
                    "the printer presented a different certificate than when it was added",
                ));
            }
            if is_timeout(&err) {
                return Err(AgentError::new(
                    ErrorCode::ConnectTimeout,
                    "the printer did not complete the TLS handshake in time",
                ));
            }
            return Err(tls_failed(&err));
        }
    }
    let pin = verifier
        .observed()
        .fingerprint
        .ok_or_else(|| tls_failed(&"the printer sent no certificate"))?;
    Ok((StreamOwned::new(connection, socket), pin))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(raw: &[u8]) -> Result<Vec<u8>, BodyError> {
        let mut cursor = io::Cursor::new(raw.to_vec());
        let mut input = Input {
            stream: &mut cursor,
            buf: Vec::new(),
            pos: 0,
        };
        let head_len = input.read_head()?;
        let mut headers = [httparse::EMPTY_HEADER; 16];
        let mut response = httparse::Response::new(&mut headers);
        response
            .parse(&input.buf[..head_len])
            .map_err(|_| BodyError::Malformed("parse"))?;
        let framing =
            Framing::from_headers(response.headers).map_err(|_| BodyError::Malformed("framing"))?;
        input.pos += head_len;
        input.read_body(framing)
    }

    #[test]
    fn reads_chunked_bodies_with_extensions_and_trailers() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3;x=y\r\nabc\r\nA\r\n0123456789\r\n0\r\nX-Trailer: 1\r\n\r\n";
        assert_eq!(read_all(raw).ok().unwrap(), b"abc0123456789");
    }

    #[test]
    fn reads_content_length_and_until_close() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabcdef";
        assert_eq!(read_all(raw).ok().unwrap(), b"abc");
        let raw = b"HTTP/1.1 200 OK\r\n\r\nabcdef";
        assert_eq!(read_all(raw).ok().unwrap(), b"abcdef");
    }

    #[test]
    fn refuses_truncated_and_bad_chunks() {
        let truncated = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nab";
        assert!(matches!(read_all(truncated), Err(BodyError::Io(_))));
        let bad_size = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n";
        assert!(matches!(read_all(bad_size), Err(BodyError::Malformed(_))));
        let short = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc";
        assert!(matches!(read_all(short), Err(BodyError::Io(_))));
        let huge = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nFFFFFFFF\r\n";
        assert!(matches!(read_all(huge), Err(BodyError::TooLarge)));
    }

    #[test]
    fn brackets_ipv6_authorities() {
        assert_eq!(authority("192.168.1.5", 631), "192.168.1.5:631");
        assert_eq!(authority("fe80::1", 631), "[fe80::1]:631");
        assert_eq!(authority("[fe80::1]", 443), "[fe80::1]:443");
        assert_eq!(authority("printer.local", 631), "printer.local:631");
    }
}

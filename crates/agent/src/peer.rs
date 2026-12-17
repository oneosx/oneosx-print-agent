//! Forwarding to another computer's agent (a "peer"): pairing with the link
//! of its pairing dialog, listing its printers, forwarding jobs and
//! previews unchanged, and following forwarded jobs.
//!
//! Peers are reached on their LAN listener over plain HTTP/1.1 with the
//! device token they issued when pairing; this agent is one of their paired
//! devices. Every function that talks to a peer blocks; call it from a
//! blocking thread. Error messages never contain the peer's address: job
//! errors are visible over HTTP, addresses only over IPC.

use std::collections::HashSet;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::agent::{Inner, lock};
use crate::clock;
use crate::error::{AgentError, ErrorCode};
use crate::ids;
use crate::job::{JobContent, JobState};
use crate::model::{
    Capabilities, CommandLanguage, PrintOptions, PrinterProfile, PrinterState, PrinterStatus,
    SpoolerJobStatus, StatusDetail,
};
use crate::preview::Preview;
use crate::printers::{self, NetworkPrinterConfig, NetworkProtocol, Printer};
use crate::queue::Tracked;
use crate::system::SpoolerJob;

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// One request and its answer, including uploading the job.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Previews of 50 pages are the largest answers.
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_HEAD_BYTES: usize = 64 * 1024;
/// Printer and job ids of a peer go into request paths.
const MAX_REMOTE_ID_CHARS: usize = 128;
const MAX_TOKEN_CHARS: usize = 256;
/// Pairing codes are 16 random bytes in base64url (`ids::pairing_code`).
const PAIRING_CODE_CHARS: usize = 22;
/// Device names are at most 64 characters on the other side.
const MAX_DEVICE_NAME_CHARS: usize = 64;

/// Another computer's agent this agent forwards jobs to, as persisted in
/// the configuration. The token is a credential for that agent (like the
/// relay secret), kept in plain text in the user-only configuration file.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PeerConfig {
    /// `peer-` + 16 hex chars.
    pub id: String,
    pub host: String,
    pub port: u16,
    /// The device token the peer issued.
    pub token: String,
    pub paired_at: String,
}

impl fmt::Debug for PeerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeerConfig")
            .field("id", &self.id)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("token", &"<redacted>")
            .field("paired_at", &self.paired_at)
            .finish()
    }
}

impl PeerConfig {
    /// Whether the entry is in the canonical form the agent writes.
    pub(crate) fn is_valid(&self) -> bool {
        is_peer_id(&self.id)
            && printers::normalize_host(&self.host).is_ok_and(|host| host == self.host)
            && self.port != 0
            && is_token(&self.token)
    }

    pub(crate) fn address(&self) -> String {
        authority(&self.host, self.port)
    }
}

/// A printer offered by another agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerPrinter {
    /// The other agent's printer id.
    pub id: String,
    pub name: String,
    pub status: PrinterStatus,
    /// Already added here (same peer and id).
    pub added: bool,
}

/// A paired agent on another computer and the printers it offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerConnection {
    /// Local peer id (`peer-` + 16 hex chars).
    pub peer: String,
    /// `host:port` of the other agent.
    pub address: String,
    pub printers: Vec<PeerPrinter>,
}

/// Where a job for an agent printer goes.
#[derive(Clone)]
pub(crate) struct AgentTarget {
    pub host: String,
    pub port: u16,
    pub token: String,
    /// The other agent's printer id.
    pub printer: String,
}

impl fmt::Debug for AgentTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentTarget")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("printer", &self.printer)
            .finish_non_exhaustive()
    }
}

impl AgentTarget {
    pub(crate) fn new(peer: &PeerConfig, printer: &str) -> Self {
        Self {
            host: peer.host.clone(),
            port: peer.port,
            token: peer.token.clone(),
            printer: printer.to_owned(),
        }
    }

    fn endpoint(&self) -> Endpoint<'_> {
        Endpoint {
            host: &self.host,
            port: self.port,
            token: Some(&self.token),
        }
    }
}

/// A peer's printer as its `GET /api/v1/printers` lists it.
#[derive(Debug, Clone)]
pub(crate) struct RemotePrinter {
    pub id: String,
    pub name: String,
    pub status: PrinterStatus,
    /// Its profile, when it is one this version understands.
    pub profile: Option<PrinterProfile>,
}

/// The document content of a job as forwarded: unchanged, with the peer's
/// printer id filled in at delivery.
#[derive(Debug, Clone)]
pub(crate) struct Forward {
    pub content: JobContent,
    pub copies: u16,
    pub options: Option<PrintOptions>,
}

/// What a probe of an agent printer found.
pub(crate) struct Probe {
    pub status: PrinterStatus,
    pub capabilities: Option<Capabilities>,
    pub profile: Option<PrinterProfile>,
}

/// Profile shown for an agent printer whose peer reports none this version
/// understands: no command language, UTF-8 (the peer encodes anyway).
pub(crate) fn fallback_profile() -> PrinterProfile {
    PrinterProfile {
        language: CommandLanguage::None,
        dpi: 300,
        encoding: "utf-8".to_owned(),
        media: None,
        calibration: Default::default(),
    }
}

fn is_peer_id(id: &str) -> bool {
    id.strip_prefix("peer-").is_some_and(|hex| {
        hex.len() == 16
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Safe in a request path without escaping.
pub(crate) fn is_remote_id(id: &str) -> bool {
    (1..=MAX_REMOTE_ID_CHARS).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Safe in an `Authorization` header.
fn is_token(token: &str) -> bool {
    (1..=MAX_TOKEN_CHARS).contains(&token.len())
        && token.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'+' | b'/' | b'=')
        })
}

/// `host:port`, IPv6 literals in brackets.
fn authority(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn bad_link() -> AgentError {
    AgentError::new(
        ErrorCode::BadRequest,
        "paste the link shown in the pairing dialog of the other computer \
         (http://<address>:<port>/m/#pair=<code>)",
    )
}

/// Splits a pairing link `http://<ip>:<port>/m/#pair=<code>` into host,
/// port and code. Nothing else is accepted.
pub(crate) fn parse_link(link: &str) -> Result<(String, u16, String), AgentError> {
    let link = link.trim();
    let rest = link
        .get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("http://"))
        .and_then(|_| link.get(7..))
        .ok_or_else(bad_link)?;
    let (authority, code) = rest.split_once("/m/#pair=").ok_or_else(bad_link)?;
    let addr: SocketAddr = authority.parse().map_err(|_| bad_link())?;
    let ip = addr.ip();
    if addr.port() == 0 || ip.is_unspecified() || ip.is_multicast() {
        return Err(bad_link());
    }
    let valid_code = code.len() == PAIRING_CODE_CHARS
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid_code {
        return Err(bad_link());
    }
    let host = match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map_or_else(|| v6.to_string(), |v4| v4.to_string()),
        IpAddr::V4(v4) => v4.to_string(),
    };
    Ok((host, addr.port(), code.to_owned()))
}

/// This computer's name, sent as the device name when pairing. `None` when
/// the system does not tell.
pub(crate) fn host_name() -> Option<String> {
    let name = system_host_name()?;
    let name: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_DEVICE_NAME_CHARS)
        .collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(windows)]
fn system_host_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

/// The name shown in Sharing settings, else the network host name.
#[cfg(target_os = "macos")]
fn system_host_name() -> Option<String> {
    let run = |program: &str, args: &[&str]| {
        std::process::Command::new(program)
            .args(args)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .filter(|name| !name.trim().is_empty())
    };
    run("/usr/sbin/scutil", &["--get", "ComputerName"]).or_else(|| run("/bin/hostname", &[]))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn system_host_name() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
}

/// Drops invalid and duplicate peers and agent printers whose peer is
/// missing; agent printers take their peer's address. Peers without
/// printers (connected, nothing added) are forgotten like after removing
/// their last printer.
pub(crate) fn sanitize(peers: &mut Vec<PeerConfig>, printers: &mut Vec<NetworkPrinterConfig>) {
    let mut seen = HashSet::new();
    peers.retain(|peer| {
        let valid = peer.is_valid() && seen.insert(peer.id.clone());
        if !valid {
            tracing::error!(entry = %peer.id, "dropping invalid peer from the configuration");
        }
        valid
    });
    printers.retain_mut(|printer| {
        let Some(peer_id) = &printer.peer else {
            return true;
        };
        match peers.iter().find(|peer| &peer.id == peer_id) {
            Some(peer) => {
                printer.host.clone_from(&peer.host);
                printer.port = peer.port;
                true
            }
            None => {
                tracing::error!(
                    entry = %printer.id,
                    "dropping agent printer without its peer from the configuration"
                );
                false
            }
        }
    });
    peers.retain(|peer| {
        printers
            .iter()
            .any(|printer| printer.peer.as_ref() == Some(&peer.id))
    });
}

/// `peer-` + 16 random hex chars.
fn peer_id() -> Result<String, AgentError> {
    Ok(format!("peer-{}", ids::hex(&ids::random_bytes::<8>()?)))
}

/// Who a request goes to.
#[derive(Clone, Copy)]
struct Endpoint<'a> {
    host: &'a str,
    port: u16,
    token: Option<&'a str>,
}

impl<'a> Endpoint<'a> {
    fn of(peer: &'a PeerConfig) -> Self {
        Self {
            host: &peer.host,
            port: peer.port,
            token: Some(&peer.token),
        }
    }
}

struct Reply {
    status: u16,
    body: Vec<u8>,
}

fn is_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

fn broken(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::WriteFailed, message)
}

fn io_failed(err: &io::Error) -> AgentError {
    if is_timeout(err) {
        broken(format!(
            "the other computer did not answer within {} s",
            REQUEST_TIMEOUT.as_secs()
        ))
    } else {
        broken(format!(
            "the connection to the other computer failed: {err}"
        ))
    }
}

/// Tries every resolved address within [`CONNECT_TIMEOUT`].
fn connect(host: &str, port: u16) -> Result<TcpStream, AgentError> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|err| {
            AgentError::new(
                ErrorCode::ConnectFailed,
                format!("cannot resolve the address of the other computer: {err}"),
            )
        })?
        .collect();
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
        _ if addrs.is_empty() => AgentError::new(
            ErrorCode::ConnectFailed,
            "the address of the other computer did not resolve",
        ),
        Some(err) if !is_timeout(&err) => AgentError::new(
            ErrorCode::ConnectFailed,
            format!("cannot connect to the other computer: {err}"),
        ),
        _ => AgentError::new(
            ErrorCode::ConnectTimeout,
            format!(
                "the other computer did not accept a connection within {} s",
                CONNECT_TIMEOUT.as_secs()
            ),
        ),
    })
}

/// One HTTP/1.1 exchange on a fresh connection (`Connection: close`),
/// bounded by [`CONNECT_TIMEOUT`] and [`REQUEST_TIMEOUT`].
///
/// Errors: `connect_failed`, `connect_timeout`, `write_failed` (the
/// connection broke, timed out or carried no valid HTTP answer).
fn exchange(
    endpoint: Endpoint<'_>,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<Reply, AgentError> {
    let mut stream = connect(endpoint.host, endpoint.port)?;
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}/{}\r\n\
         Accept: application/json\r\nConnection: close\r\n",
        authority(endpoint.host, endpoint.port),
        crate::SERVICE_NAME,
        crate::VERSION,
    );
    if let Some(token) = endpoint.token {
        head.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if let Some(body) = body {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    head.push_str("\r\n");
    let remaining = |deadline: Instant| {
        let left = deadline.saturating_duration_since(Instant::now());
        // A zero timeout means "none" to the socket.
        (!left.is_zero())
            .then_some(left)
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))
    };
    let mut send = |bytes: &[u8]| -> io::Result<()> {
        stream.set_write_timeout(Some(remaining(deadline)?))?;
        stream.write_all(bytes)
    };
    send(head.as_bytes()).map_err(|err| io_failed(&err))?;
    if let Some(body) = body {
        send(body).map_err(|err| io_failed(&err))?;
    }
    stream.flush().map_err(|err| io_failed(&err))?;
    read_reply(&mut stream, deadline, remaining)
}

enum Framing {
    Length(usize),
    Chunked,
    UntilClose,
}

fn read_reply(
    stream: &mut TcpStream,
    deadline: Instant,
    remaining: impl Fn(Instant) -> io::Result<Duration>,
) -> Result<Reply, AgentError> {
    let mut buf: Vec<u8> = Vec::with_capacity(16 * 1024);
    let mut chunk = vec![0; 64 * 1024];
    let mut head: Option<(u16, usize, Framing)> = None;
    loop {
        if head.is_none() {
            head = parse_head(&buf)?;
            if head.is_none() && buf.len() > MAX_HEAD_BYTES {
                return Err(broken("the other computer sent an oversized answer header"));
            }
        }
        if let Some((status, start, Framing::Length(length))) = &head
            && buf.len() >= start + length
        {
            buf.truncate(start + length);
            buf.drain(..*start);
            return Ok(Reply {
                status: *status,
                body: buf,
            });
        }
        let read = stream
            .set_read_timeout(Some(remaining(deadline).map_err(|err| io_failed(&err))?))
            .and_then(|()| stream.read(&mut chunk));
        let n = match read {
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(io_failed(&err)),
        };
        if n == 0 {
            let Some((status, start, framing)) = head else {
                return Err(broken(
                    "the other computer closed the connection without answering",
                ));
            };
            let body = &buf[start..];
            let body = match framing {
                Framing::Length(_) => {
                    return Err(broken("the answer of the other computer was cut off"));
                }
                Framing::Chunked => dechunk(body)
                    .ok_or_else(|| broken("the answer of the other computer was cut off"))?,
                Framing::UntilClose => body.to_vec(),
            };
            return Ok(Reply { status, body });
        }
        if buf.len() + n > MAX_RESPONSE_BYTES {
            return Err(broken("the answer of the other computer is too large"));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// Status, body offset and framing once the header is complete.
fn parse_head(buf: &[u8]) -> Result<Option<(u16, usize, Framing)>, AgentError> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut response = httparse::Response::new(&mut headers);
    let start = match response.parse(buf) {
        Ok(httparse::Status::Complete(start)) => start,
        Ok(httparse::Status::Partial) => return Ok(None),
        Err(_) => return Err(broken("the other computer sent an invalid answer")),
    };
    let status = response
        .code
        .ok_or_else(|| broken("the other computer sent an invalid answer"))?;
    let header = |name: &str| {
        response
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .and_then(|h| std::str::from_utf8(h.value).ok())
            .map(str::trim)
    };
    let framing = if header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked"))
    {
        Framing::Chunked
    } else if let Some(length) = header("content-length") {
        let length: usize = length
            .parse()
            .map_err(|_| broken("the other computer sent an invalid answer"))?;
        if length > MAX_RESPONSE_BYTES {
            return Err(broken("the answer of the other computer is too large"));
        }
        Framing::Length(length)
    } else {
        Framing::UntilClose
    };
    Ok(Some((status, start, framing)))
}

/// Decodes a complete chunked body; `None` when it is cut off or malformed.
fn dechunk(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    loop {
        let line_end = data.windows(2).position(|w| w == b"\r\n")?;
        let line = std::str::from_utf8(&data[..line_end]).ok()?;
        let size = line.split(';').next()?.trim();
        let size = usize::from_str_radix(size, 16).ok()?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(data.get(..size)?);
        data = data.get(size..)?.strip_prefix(b"\r\n")?;
    }
}

/// The error a peer answered with: 401 means it revoked this computer;
/// other errors carry the agent error body `{"error":{"code","message"}}`.
fn remote_error(status: u16, body: &[u8]) -> AgentError {
    if status == 401 {
        return AgentError::new(
            ErrorCode::PeerUnauthorized,
            "the other computer no longer accepts this one; connect it again",
        );
    }
    #[derive(Deserialize)]
    struct Body {
        error: RemoteError,
    }
    match serde_json::from_slice::<Body>(body) {
        Ok(body) => body.error.into_error(),
        Err(_) => AgentError::new(
            ErrorCode::PrinterError,
            format!("the other computer answered with HTTP status {status}"),
        ),
    }
}

/// An error as another agent reports it; codes this version does not know
/// become `printer_error`.
#[derive(Deserialize)]
struct RemoteError {
    code: String,
    #[serde(default)]
    message: String,
}

impl RemoteError {
    fn into_error(self) -> AgentError {
        let code = serde_json::from_value(serde_json::Value::String(self.code))
            .unwrap_or(ErrorCode::PrinterError);
        AgentError::new(code, self.message)
    }
}

fn invalid_answer(err: &serde_json::Error) -> AgentError {
    broken(format!(
        "the other computer sent an unexpected answer: {err}"
    ))
}

/// Sends a request and decodes a successful JSON answer.
fn call<T: DeserializeOwned>(
    endpoint: Endpoint<'_>,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<T, AgentError> {
    let reply = exchange(endpoint, method, path, body)?;
    if !(200..300).contains(&reply.status) {
        return Err(remote_error(reply.status, &reply.body));
    }
    serde_json::from_slice(&reply.body).map_err(|err| invalid_answer(&err))
}

fn encode(body: &impl Serialize) -> Result<Vec<u8>, AgentError> {
    serde_json::to_vec(body).map_err(|err| {
        AgentError::new(
            ErrorCode::Internal,
            format!("cannot encode the request: {err}"),
        )
    })
}

/// Redeems a pairing code; returns the device token.
///
/// Errors: `pairing_code_invalid`, `connect_failed`, `connect_timeout`,
/// `write_failed`.
fn pair(
    host: &str,
    port: u16,
    code: &str,
    device_name: Option<&str>,
) -> Result<String, AgentError> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct PairBody<'a> {
        code: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        device_name: Option<&'a str>,
    }
    #[derive(Deserialize)]
    struct Paired {
        token: String,
    }
    let body = encode(&PairBody { code, device_name })?;
    let endpoint = Endpoint {
        host,
        port,
        token: None,
    };
    let paired: Paired = call(endpoint, "POST", "/api/v1/pair", Some(&body))?;
    if !is_token(&paired.token) {
        return Err(broken("the other computer sent an unusable token"));
    }
    Ok(paired.token)
}

/// The printers a peer offers. Its own agent printers are left out, so
/// jobs never travel through more than one forwarding hop (no loops).
fn printers(endpoint: Endpoint<'_>) -> Result<Vec<RemotePrinter>, AgentError> {
    #[derive(Deserialize)]
    struct List {
        printers: Vec<serde_json::Value>,
    }
    let list: List = call(endpoint, "GET", "/api/v1/printers", None)?;
    Ok(list
        .printers
        .into_iter()
        .filter_map(remote_printer)
        .collect())
}

/// Reads one listed printer leniently: unknown status values read as
/// unknown and an unknown profile is left out.
fn remote_printer(value: serde_json::Value) -> Option<RemotePrinter> {
    let id = value.get("id")?.as_str()?;
    if !is_remote_id(id) || value.get("protocol").and_then(|p| p.as_str()) == Some("agent") {
        return None;
    }
    let name = value
        .get("name")
        .and_then(|name| name.as_str())
        .unwrap_or(id);
    let status = value
        .get("status")
        .and_then(|status| PrinterStatus::deserialize(status).ok())
        .unwrap_or_else(PrinterStatus::unknown);
    let profile = value
        .get("profile")
        .and_then(|profile| PrinterProfile::deserialize(profile).ok());
    Some(RemotePrinter {
        id: id.to_owned(),
        name: name.to_owned(),
        status,
        profile,
    })
}

fn capabilities(endpoint: Endpoint<'_>, id: &str) -> Result<Capabilities, AgentError> {
    call(
        endpoint,
        "GET",
        &format!("/api/v1/printers/{id}/capabilities"),
        None,
    )
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ForwardBody<'a> {
    printer: &'a str,
    content: &'a JobContent,
    copies: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    idempotency_key: Option<&'a str>,
    document_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<&'a PrintOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_pages: Option<u8>,
}

/// A job as another agent reports it, read leniently.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteJob {
    id: String,
    state: JobState,
    #[serde(default)]
    tracking: bool,
    #[serde(default)]
    spooler: Option<serde_json::Value>,
    #[serde(default)]
    error: Option<RemoteError>,
}

/// Submits a job to the peer's printer; returns the peer's job id. The
/// idempotency key is this agent's job id: when the answer is lost, the
/// request is sent once more and the peer returns the job it already has.
///
/// Errors: `peer_unauthorized`, the peer's error for a refused job,
/// `connect_failed`, `connect_timeout`, `write_failed`.
pub(crate) fn submit(
    target: &AgentTarget,
    job_id: &str,
    document_name: &str,
    forward: &Forward,
) -> Result<String, AgentError> {
    let body = encode(&ForwardBody {
        printer: &target.printer,
        content: &forward.content,
        copies: forward.copies,
        idempotency_key: Some(job_id),
        document_name,
        options: forward.options.as_ref(),
        max_pages: None,
    })?;
    let send = || call::<RemoteJob>(target.endpoint(), "POST", "/api/v1/jobs", Some(&body));
    let job = match send() {
        Err(err) if err.code == ErrorCode::WriteFailed => {
            tracing::info!(job = %job_id, error = %err.message, "sending the job to the other computer again");
            send()?
        }
        result => result?,
    };
    if !is_remote_id(&job.id) {
        return Err(broken("the other computer sent an unusable job id"));
    }
    Ok(job.id)
}

/// Where a forwarded job is: still in progress on the peer (queued there,
/// being sent or tracked), printed, ended without printing (with the
/// peer's error), or no longer followed.
pub(crate) fn progress(target: &AgentTarget, remote_job: &str) -> Result<Tracked, AgentError> {
    let job: RemoteJob = match call(
        target.endpoint(),
        "GET",
        &format!("/api/v1/jobs/{remote_job}"),
        None,
    ) {
        Ok(job) => job,
        // The peer restarted or dropped the record: the outcome is unknown.
        Err(err) if err.code == ErrorCode::JobNotFound => return Ok(Tracked::Untracked),
        Err(err) => return Err(err),
    };
    Ok(tracked(job))
}

fn present(status: Vec<SpoolerJobStatus>, printed: bool) -> Tracked {
    Tracked::Spooler(SpoolerJob::Present {
        status,
        printed,
        deleting: false,
    })
}

fn tracked(job: RemoteJob) -> Tracked {
    match job.state {
        JobState::Queued => present(vec![SpoolerJobStatus::Queued], false),
        JobState::Sending => present(vec![SpoolerJobStatus::Spooling], false),
        JobState::Submitted if job.tracking => present(
            job.spooler
                .and_then(|status| Vec::deserialize(status).ok())
                .unwrap_or_default(),
            false,
        ),
        JobState::Submitted => Tracked::Untracked,
        JobState::Printed => present(Vec::new(), true),
        JobState::Failed | JobState::Canceled | JobState::Expired => {
            Tracked::Failed(job.error.map_or_else(
                || {
                    let code = if job.state == JobState::Failed {
                        ErrorCode::PrinterError
                    } else {
                        ErrorCode::JobCanceled
                    };
                    AgentError::new(code, "the job ended on the other computer without printing")
                },
                RemoteError::into_error,
            ))
        }
    }
}

/// Page images of a job, made by the peer for its printer.
pub(crate) fn preview(
    target: &AgentTarget,
    document_name: &str,
    forward: &Forward,
    max_pages: u8,
) -> Result<Preview, AgentError> {
    let body = encode(&ForwardBody {
        printer: &target.printer,
        content: &forward.content,
        copies: forward.copies,
        idempotency_key: None,
        document_name,
        options: forward.options.as_ref(),
        max_pages: Some(max_pages),
    })?;
    call(target.endpoint(), "POST", "/api/v1/preview", Some(&body))
}

/// Status, capabilities and profile of an agent printer: unreachable peers
/// are offline, a printer the peer no longer offers is in error.
pub(crate) fn probe(target: &AgentTarget) -> Probe {
    let failed = |state, details| Probe {
        status: PrinterStatus {
            state,
            details,
            spooler_jobs: None,
        },
        capabilities: None,
        profile: None,
    };
    let listed = match printers(target.endpoint()) {
        Ok(listed) => listed,
        Err(err) => {
            tracing::debug!(code = ?err.code, error = %err.message, "agent printer probe failed");
            return match err.code {
                ErrorCode::ConnectFailed | ErrorCode::ConnectTimeout | ErrorCode::WriteFailed => {
                    failed(PrinterState::Offline, vec![StatusDetail::Unreachable])
                }
                _ => failed(PrinterState::Error, Vec::new()),
            };
        }
    };
    let Some(printer) = listed.into_iter().find(|p| p.id == target.printer) else {
        return failed(PrinterState::Error, vec![StatusDetail::NotAvailable]);
    };
    Probe {
        status: printer.status,
        capabilities: capabilities(target.endpoint(), &printer.id).ok(),
        profile: printer.profile,
    }
}

impl Inner {
    /// Errors: `not_found`.
    pub(crate) fn peer(&self, id: &str) -> Result<PeerConfig, AgentError> {
        lock(&self.config)
            .peers
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .ok_or_else(|| AgentError::new(ErrorCode::NotFound, format!("no peer with id {id:?}")))
    }

    /// The peer's printers, marked when already added.
    fn connection(&self, peer: &PeerConfig) -> Result<PeerConnection, AgentError> {
        let listed = printers(Endpoint::of(peer))?;
        let config = lock(&self.config);
        let added = |id: &str| {
            config.network_printers.iter().any(|p| {
                p.peer.as_deref() == Some(peer.id.as_str())
                    && p.remote_printer.as_deref() == Some(id)
            })
        };
        Ok(PeerConnection {
            peer: peer.id.clone(),
            address: peer.address(),
            printers: listed
                .into_iter()
                .map(|p| PeerPrinter {
                    added: added(&p.id),
                    id: p.id,
                    name: p.name,
                    status: p.status,
                })
                .collect(),
        })
    }

    /// Pairs with the agent behind `link` and stores it. Pairing again with
    /// a known address replaces that peer's token, so its printers keep
    /// working. Blocking.
    fn connect_peer_blocking(self: &Arc<Self>, link: &str) -> Result<PeerConnection, AgentError> {
        let (host, port, code) = parse_link(link)?;
        let device_name = host_name();
        let token = pair(&host, port, &code, device_name.as_deref())?;
        let known = lock(&self.config)
            .peers
            .iter()
            .find(|p| p.host == host && p.port == port)
            .map(|p| p.id.clone());
        let peer = PeerConfig {
            id: match known {
                Some(id) => id,
                None => peer_id()?,
            },
            host,
            port,
            token,
            paired_at: clock::now(),
        };
        self.update_config(|config| {
            match config.peers.iter_mut().find(|p| p.id == peer.id) {
                Some(stored) => *stored = peer.clone(),
                None => config.peers.push(peer.clone()),
            }
            Ok(())
        })?;
        tracing::info!(peer = %peer.id, "paired with another computer's agent");
        // A new token may make its printers reachable again.
        self.probe_soon();
        self.connection(&peer)
    }

    /// Adds printers of a stored peer; already added ones are returned as
    /// they are. Blocking.
    fn add_peer_printers_blocking(
        self: &Arc<Self>,
        peer_id: &str,
        wanted: &[String],
    ) -> Result<Vec<Printer>, AgentError> {
        let peer = self.peer(peer_id)?;
        if wanted.is_empty() {
            return Err(AgentError::new(
                ErrorCode::BadRequest,
                "choose at least one printer",
            ));
        }
        let mut unique: Vec<&String> = Vec::with_capacity(wanted.len());
        for id in wanted {
            if !unique.contains(&id) {
                unique.push(id);
            }
        }
        let listed = printers(Endpoint::of(&peer))?;
        let mut added = Vec::new();
        let mut local_ids = Vec::with_capacity(unique.len());
        for id in unique {
            let remote = listed.iter().find(|p| &p.id == id).ok_or_else(|| {
                AgentError::new(
                    ErrorCode::PrinterNotFound,
                    format!("the other computer has no printer {id:?}"),
                )
            })?;
            let existing = lock(&self.config)
                .network_printers
                .iter()
                .find(|p| {
                    p.peer.as_deref() == Some(peer_id)
                        && p.remote_printer.as_deref() == Some(id.as_str())
                })
                .map(|p| p.id.clone());
            if let Some(existing) = existing {
                local_ids.push(existing);
                continue;
            }
            let config = NetworkPrinterConfig {
                id: ids::network_printer_id()?,
                name: printers::display_name(&remote.name, &remote.id),
                host: peer.host.clone(),
                port: peer.port,
                protocol: NetworkProtocol::Agent,
                path: None,
                tls_pin: None,
                profile: printers::agent_profile(remote.profile.clone()),
                peer: Some(peer.id.clone()),
                remote_printer: Some(remote.id.clone()),
            };
            let capabilities = capabilities(Endpoint::of(&peer), &remote.id).ok();
            local_ids.push(config.id.clone());
            added.push((config, remote.status.clone(), capabilities));
        }
        if !added.is_empty() {
            self.update_config(|config| {
                if !config.peers.iter().any(|p| p.id == peer_id) {
                    return Err(AgentError::new(
                        ErrorCode::NotFound,
                        format!("no peer with id {peer_id:?}"),
                    ));
                }
                config
                    .network_printers
                    .extend(added.iter().map(|(printer, _, _)| printer.clone()));
                Ok(())
            })?;
            for (printer, status, capabilities) in added {
                tracing::info!(printer = %printer.id, peer = %peer_id, "agent printer added");
                self.remember_agent_probe(&printer.id, status, capabilities);
            }
            self.publish_printers();
        }
        let printers = self.printer_list();
        local_ids
            .iter()
            .map(|id| {
                printers
                    .iter()
                    .find(|p| &p.id == id)
                    .cloned()
                    .ok_or_else(|| {
                        AgentError::new(ErrorCode::PrinterNotFound, "the printer was removed")
                    })
            })
            .collect()
    }

    pub(crate) async fn connect_peer(
        self: &Arc<Self>,
        link: String,
    ) -> Result<PeerConnection, AgentError> {
        let inner = Arc::clone(self);
        blocking(move || inner.connect_peer_blocking(&link)).await
    }

    pub(crate) async fn peer_printers(
        self: &Arc<Self>,
        peer: String,
    ) -> Result<PeerConnection, AgentError> {
        let inner = Arc::clone(self);
        blocking(move || inner.connection(&inner.peer(&peer)?)).await
    }

    pub(crate) async fn add_peer_printers(
        self: &Arc<Self>,
        peer: String,
        printers: Vec<String>,
    ) -> Result<Vec<Printer>, AgentError> {
        let inner = Arc::clone(self);
        blocking(move || inner.add_peer_printers_blocking(&peer, &printers)).await
    }

    /// Checks that the agent at `host:port` accepts the stored token of
    /// `peer` before the peer is re-addressed. Blocking.
    pub(crate) fn check_peer_address(
        &self,
        peer: &PeerConfig,
        host: &str,
        port: u16,
    ) -> Result<(), AgentError> {
        let endpoint = Endpoint {
            host,
            port,
            token: Some(&peer.token),
        };
        printers(endpoint).map(drop)
    }
}

async fn blocking<T: Send + 'static>(
    call: impl FnOnce() -> Result<T, AgentError> + Send + 'static,
) -> Result<T, AgentError> {
    tokio::task::spawn_blocking(call)
        .await
        .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?
}

#[cfg(test)]
mod tests;

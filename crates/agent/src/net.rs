//! RAW TCP ("port 9100", JetDirect) transport for network printers.
//!
//! Every function blocks; call them from a blocking thread. Error messages
//! never contain the printer address, because job errors are visible over
//! HTTP and addresses are only shown over IPC.

use std::io::{self, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use crate::error::{AgentError, ErrorCode};
use crate::model::{PrinterState, PrinterStatus, StatusDetail};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Sends `data` as one document: connect, write everything, half-close and
/// close. Success means the printer's TCP stack accepted every byte.
///
/// Errors: `connect_failed`, `connect_timeout`, `write_failed`.
pub(crate) fn send(host: &str, port: u16, data: &[u8]) -> Result<(), AgentError> {
    send_with(host, port, data, CONNECT_TIMEOUT, WRITE_TIMEOUT)
}

fn send_with(
    host: &str,
    port: u16,
    data: &[u8],
    connect_timeout: Duration,
    write_timeout: Duration,
) -> Result<(), AgentError> {
    let mut stream = connect(host, port, connect_timeout)?;
    stream
        .set_write_timeout(Some(write_timeout))
        .map_err(write_failed)?;
    stream.write_all(data).map_err(write_failed)?;
    stream.flush().map_err(write_failed)?;
    stream.shutdown(Shutdown::Write).map_err(write_failed)?;
    Ok(())
}

/// TCP connect probe: `ready` when the port accepts a connection, else
/// `offline` + `unreachable`.
pub(crate) fn probe(host: &str, port: u16) -> PrinterStatus {
    match connect(host, port, PROBE_TIMEOUT) {
        Ok(_) => PrinterStatus {
            state: PrinterState::Ready,
            details: Vec::new(),
            spooler_jobs: None,
        },
        Err(_) => PrinterStatus {
            state: PrinterState::Offline,
            details: vec![StatusDetail::Unreachable],
            spooler_jobs: None,
        },
    }
}

/// Tries every resolved address within one overall `timeout`.
fn connect(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, AgentError> {
    let deadline = Instant::now() + timeout;
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|err| {
            AgentError::new(
                ErrorCode::ConnectFailed,
                format!("cannot resolve the printer address: {err}"),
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
            "the printer address did not resolve to any IP address",
        ),
        Some(err) if !is_timeout(&err) => AgentError::new(
            ErrorCode::ConnectFailed,
            format!("cannot connect to the printer: {err}"),
        ),
        _ => AgentError::new(
            ErrorCode::ConnectTimeout,
            format!(
                "the printer did not accept a connection within {} ms",
                timeout.as_millis()
            ),
        ),
    })
}

fn is_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

fn write_failed(err: io::Error) -> AgentError {
    let message = if is_timeout(&err) {
        "the printer stopped accepting data (write timed out)".to_owned()
    } else {
        format!("sending to the printer failed: {err}")
    };
    AgentError::new(ErrorCode::WriteFailed, message)
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::{Ipv4Addr, TcpListener};
    use std::thread;

    use super::*;

    fn local_listener() -> (TcpListener, u16) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    #[test]
    fn sends_bytes_unchanged_and_half_closes() {
        let (listener, port) = local_listener();
        let receiver = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut received = Vec::new();
            // read_to_end returns only once the sender shut down its side.
            socket.read_to_end(&mut received).unwrap();
            received
        });
        let mut data =
            b"SIZE 60 mm,40 mm\r\nTEXT 10,10,\"TSS24.BF2\",0,1,1,\"\xd6\xd0\"\r\n".to_vec();
        data.extend((0..=255u8).cycle().take(300_000));
        send("127.0.0.1", port, &data).unwrap();
        assert_eq!(receiver.join().unwrap(), data);
    }

    #[test]
    fn refused_connection_is_connect_failed() {
        let (listener, port) = local_listener();
        drop(listener);
        let err = send("127.0.0.1", port, b"x").unwrap_err();
        assert_eq!(err.code, ErrorCode::ConnectFailed);
        assert!(!err.message.contains("127.0.0.1"), "{}", err.message);
    }

    #[test]
    fn unroutable_address_fails_within_the_connect_timeout() {
        // TEST-NET-1 is never routed: with a default route the SYN vanishes
        // (timeout); without one the OS refuses at once (connect_failed).
        // Either way the job must fail promptly instead of hanging.
        let started = Instant::now();
        let err = send_with(
            "192.0.2.1",
            9100,
            b"x",
            Duration::from_millis(300),
            WRITE_TIMEOUT,
        )
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(
            matches!(
                err.code,
                ErrorCode::ConnectTimeout | ErrorCode::ConnectFailed
            ),
            "{err:?}"
        );
    }

    #[test]
    fn timeout_errors_map_to_connect_timeout() {
        let (listener, port) = local_listener();
        drop(listener);
        // A zero budget never attempts a connection and reports a timeout.
        let err = connect("127.0.0.1", port, Duration::ZERO).unwrap_err();
        assert_eq!(err.code, ErrorCode::ConnectTimeout);
    }

    // Windows loopback keeps accepting data into dynamically grown send
    // buffers (64 MiB went through on the CI runner), so a stalled receiver
    // cannot be simulated over loopback there.
    #[cfg(not(windows))]
    #[test]
    fn stalled_printer_is_write_failed() {
        let (listener, port) = local_listener();
        let holder = thread::spawn(move || {
            // Accept but never read, so the socket buffers fill up.
            let (socket, _) = listener.accept().unwrap();
            thread::sleep(Duration::from_secs(3));
            drop(socket);
        });
        let data = vec![0u8; 64 * 1024 * 1024];
        let err = send_with(
            "127.0.0.1",
            port,
            &data,
            CONNECT_TIMEOUT,
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::WriteFailed);
        holder.join().unwrap();
    }

    #[test]
    fn probe_reports_reachability() {
        let (listener, port) = local_listener();
        assert_eq!(probe("127.0.0.1", port).state, PrinterState::Ready);
        drop(listener);
        let status = probe("127.0.0.1", port);
        assert_eq!(status.state, PrinterState::Offline);
        assert_eq!(status.details, vec![StatusDetail::Unreachable]);
    }
}

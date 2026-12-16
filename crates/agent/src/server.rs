use std::io;
use std::net::{IpAddr, SocketAddr};
use std::ops::RangeInclusive;

use tokio::net::TcpListener;

/// Ports the agent tries in order. The JS SDK probes the same range, so the
/// two must change together.
pub const DEFAULT_PORTS: RangeInclusive<u16> = 19100..=19109;

#[derive(Debug, thiserror::Error)]
pub enum BindError {
    #[error("ports {first}-{last} are all unavailable")]
    PortsExhausted { first: u16, last: u16 },
    #[error("cannot listen on {addr}: {source}")]
    Io {
        addr: SocketAddr,
        #[source]
        source: io::Error,
    },
}

impl BindError {
    /// Stable machine-readable code; the UI maps it to a localized message.
    pub fn code(&self) -> &'static str {
        match self {
            Self::PortsExhausted { .. } => "ports_exhausted",
            Self::Io { .. } => "listen_failed",
        }
    }
}

/// Binds the first available port among `ports`.
///
/// A port that is in use, or that Windows reserves for Hyper-V (reported as
/// access denied), is skipped. Any other error aborts, because the next port
/// would fail the same way.
pub async fn bind(
    ip: IpAddr,
    ports: impl IntoIterator<Item = u16>,
) -> Result<TcpListener, BindError> {
    let mut tried: Option<(u16, u16)> = None;
    for port in ports {
        let addr = SocketAddr::new(ip, port);
        match TcpListener::bind(addr).await {
            Ok(listener) => return Ok(listener),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
                ) =>
            {
                tracing::debug!(%addr, error = %err, "port unavailable, trying next");
                tried = Some(tried.map_or((port, port), |(first, _)| (first, port)));
            }
            Err(source) => return Err(BindError::Io { addr, source }),
        }
    }
    let (first, last) = tried.unwrap_or_default();
    Err(BindError::PortsExhausted { first, last })
}

/// Serves the HTTP API until the listener fails.
pub async fn serve(listener: TcpListener) -> io::Result<()> {
    axum::serve(listener, crate::http::router()).await
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    async fn occupied_port() -> (TcpListener, u16) {
        let listener = TcpListener::bind((LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    #[tokio::test]
    async fn skips_port_in_use() {
        let (_held, busy) = occupied_port().await;
        // Port 0 lets the OS pick a free port, so the fallback always succeeds.
        let listener = bind(LOCALHOST, [busy, 0]).await.unwrap();
        assert_ne!(listener.local_addr().unwrap().port(), busy);
    }

    #[tokio::test]
    async fn reports_exhausted_range() {
        let (_a, first) = occupied_port().await;
        let (_b, last) = occupied_port().await;
        let err = bind(LOCALHOST, [first, last]).await.unwrap_err();
        assert!(
            matches!(err, BindError::PortsExhausted { first: f, last: l } if f == first && l == last)
        );
        assert_eq!(err.code(), "ports_exhausted");
    }
}

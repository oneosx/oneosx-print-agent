//! Listening socket lifecycle.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener, ListenerExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::agent::Inner;
use crate::error::{AgentError, ErrorCode};

/// Ports the agent tries in order. The JS SDK probes the same range, so the
/// two must change together.
pub const DEFAULT_PORTS: RangeInclusive<u16> = 19100..=19109;

#[derive(Debug, thiserror::Error)]
pub(crate) enum BindError {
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
    pub(crate) fn code(&self) -> ErrorCode {
        match self {
            Self::PortsExhausted { .. } => ErrorCode::PortsExhausted,
            Self::Io { .. } => ErrorCode::ListenFailed,
        }
    }
}

impl From<BindError> for AgentError {
    fn from(err: BindError) -> Self {
        AgentError::new(err.code(), err.to_string())
    }
}

/// Binds the first available port among `ports`.
///
/// A port that is in use, or that Windows reserves for Hyper-V (reported as
/// access denied), is skipped. Any other error aborts, because the next port
/// would fail the same way.
pub(crate) async fn bind(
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

/// A running HTTP listener.
#[derive(Debug)]
pub(crate) struct ServerHandle {
    port: u16,
    shutdown: watch::Sender<bool>,
    /// Resolves once the listening socket is closed.
    closed: oneshot::Receiver<()>,
}

impl ServerHandle {
    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// Stops accepting connections and returns once the port is released.
    /// Open connections finish their current request; event streams end.
    pub(crate) async fn stop(self) {
        self.shutdown.send_replace(true);
        // Err means the sender was dropped together with the listener.
        let _ = self.closed.await;
    }
}

/// Binds and serves the HTTP API in the background, with `extra` routes
/// merged in (see [`crate::http::router`]) and over TLS when `tls` is set.
pub(crate) async fn start(
    inner: Arc<Inner>,
    ip: IpAddr,
    ports: Vec<u16>,
    extra: Option<Router>,
    tls: Option<Arc<rustls::ServerConfig>>,
) -> Result<ServerHandle, BindError> {
    let listener = bind(ip, ports).await?;
    let addr = listener.local_addr().map_err(|source| BindError::Io {
        addr: SocketAddr::new(ip, 0),
        source,
    })?;
    let (shutdown, shutdown_rx) = watch::channel(false);
    let (closed_tx, closed) = oneshot::channel::<()>();
    let app = crate::http::router(inner, shutdown_rx.clone(), extra);
    // The closures own `closed_tx`; axum drops it with the listener, which
    // tells `stop` that the port is free again.
    match tls {
        None => spawn_serve(
            listener.tap_io(move |stream| {
                let _ = &closed_tx;
                set_nodelay(stream);
            }),
            app,
            shutdown_rx,
            addr,
        ),
        Some(config) => spawn_serve(
            TlsListener::new(listener, config).tap_io(move |stream| {
                let _ = &closed_tx;
                set_nodelay(stream.get_ref().0);
            }),
            app,
            shutdown_rx,
            addr,
        ),
    }
    Ok(ServerHandle {
        port: addr.port(),
        shutdown,
        closed,
    })
}

fn set_nodelay(stream: &TcpStream) {
    if let Err(err) = stream.set_nodelay(true) {
        tracing::trace!(error = %err, "cannot set TCP_NODELAY");
    }
}

fn spawn_serve<L>(listener: L, app: Router, mut shutdown: watch::Receiver<bool>, addr: SocketAddr)
where
    L: Listener<Addr = SocketAddr>,
    for<'a> SocketAddr: Connected<IncomingStream<'a, L>>,
{
    let app = app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move {
        let signal = async move {
            let _ = shutdown.wait_for(|stop| *stop).await;
        };
        if let Err(err) = axum::serve(listener, app)
            .with_graceful_shutdown(signal)
            .await
        {
            tracing::error!(%addr, error = %err, "HTTP service stopped");
        }
    });
}

/// A TLS handshake that has not finished by then is dropped.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Accepts TCP connections and yields them once their TLS handshake
/// completes. Handshakes run concurrently, so a stalled client cannot hold
/// up others; dropping the listener closes the socket and aborts pending
/// handshakes.
struct TlsListener {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
    handshakes: JoinSet<Option<(TlsStream<TcpStream>, SocketAddr)>>,
}

impl TlsListener {
    fn new(tcp: TcpListener, config: Arc<rustls::ServerConfig>) -> Self {
        Self {
            tcp,
            acceptor: TlsAcceptor::from(config),
            handshakes: JoinSet::new(),
        }
    }
}

impl Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            tokio::select! {
                accepted = self.tcp.accept() => match accepted {
                    Ok((stream, peer)) => {
                        let acceptor = self.acceptor.clone();
                        self.handshakes.spawn(async move {
                            match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                                Ok(Ok(stream)) => Some((stream, peer)),
                                Ok(Err(err)) => {
                                    tracing::debug!(%peer, error = %err, "TLS handshake failed");
                                    None
                                }
                                Err(_) => {
                                    tracing::debug!(%peer, "TLS handshake timed out");
                                    None
                                }
                            }
                        });
                    }
                    // Per-connection errors (reset before accept) are
                    // harmless; others (out of file descriptors) need a
                    // pause before retrying.
                    Err(err) => {
                        tracing::debug!(error = %err, "accept failed");
                        if !matches!(
                            err.kind(),
                            io::ErrorKind::ConnectionAborted
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::ConnectionRefused
                        ) {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        }
                    }
                },
                Some(done) = self.handshakes.join_next() => {
                    if let Ok(Some(connection)) = done {
                        return connection;
                    }
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

/// IPv4 addresses of this computer that a phone on the same LAN can reach,
/// best first. Used for `ServiceStatus.addresses` and the pairing URL.
pub(crate) fn lan_addresses() -> Vec<Ipv4Addr> {
    let interfaces = match if_addrs::get_if_addrs() {
        Ok(interfaces) => interfaces,
        Err(err) => {
            tracing::warn!(error = %err, "cannot list network interfaces");
            return Vec::new();
        }
    };
    rank_lan_addresses(
        interfaces
            .iter()
            .filter_map(|interface| match &interface.addr {
                if_addrs::IfAddr::V4(v4) => Some(InterfaceV4 {
                    name: &interface.name,
                    ip: v4.ip,
                    netmask: v4.netmask,
                    broadcast: v4.broadcast,
                    point_to_point: interface.is_p2p(),
                }),
                if_addrs::IfAddr::V6(_) => None,
            }),
    )
}

/// One IPv4 address of a network interface.
#[derive(Debug, Clone, Copy)]
struct InterfaceV4<'a> {
    name: &'a str,
    ip: Ipv4Addr,
    netmask: Ipv4Addr,
    broadcast: Option<Ipv4Addr>,
    point_to_point: bool,
}

/// Interface name prefixes (case-insensitive) of tunnels, VPNs, container
/// bridges and other virtual adapters on macOS and Linux.
const VIRTUAL_PREFIXES: &[&str] = &[
    "utun",
    "tun",
    "tap",
    "ppp",
    "ipsec",
    "wg",
    "gif",
    "stf",
    "awdl",
    "llw",
    "bridge",
    "docker",
    "br-",
    "veth",
    "virbr",
    "vmnet",
    "vboxnet",
    "zt",
    "tailscale",
];

/// Fragments (case-insensitive) of Windows adapter names that denote
/// virtual or tunnel adapters.
const VIRTUAL_FRAGMENTS: &[&str] = &[
    "vethernet",
    "virtualbox",
    "vmware",
    "hyper-v",
    "wsl",
    "loopback",
    "tap-",
    "wireguard",
    "tailscale",
    "zerotier",
];

fn is_virtual_interface(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    VIRTUAL_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || VIRTUAL_FRAGMENTS
            .iter()
            .any(|fragment| name.contains(fragment))
}

/// Keeps addresses a LAN peer can reach and orders them: 192.168/16, then
/// 172.16/12, then 10/8, then public; within a class, interfaces with a
/// broadcast address (real LAN segments) first.
fn rank_lan_addresses<'a>(interfaces: impl IntoIterator<Item = InterfaceV4<'a>>) -> Vec<Ipv4Addr> {
    let mut ranked: Vec<((u8, bool, Ipv4Addr), Ipv4Addr)> = interfaces
        .into_iter()
        .filter(|i| {
            !i.ip.is_loopback()
                && !i.ip.is_link_local()
                && !i.ip.is_unspecified()
                && !i.point_to_point
                && i.netmask != Ipv4Addr::BROADCAST
                && !is_virtual_interface(i.name)
        })
        .map(|i| {
            let [a, b, ..] = i.ip.octets();
            let class = match (a, b) {
                (192, 168) => 0,
                (172, 16..=31) => 1,
                (10, _) => 2,
                _ => 3,
            };
            ((class, i.broadcast.is_none(), i.ip), i.ip)
        })
        .collect();
    ranked.sort_unstable_by_key(|(key, _)| *key);
    let mut addresses: Vec<Ipv4Addr> = Vec::with_capacity(ranked.len());
    for (_, ip) in ranked {
        if !addresses.contains(&ip) {
            addresses.push(ip);
        }
    }
    addresses
}

#[cfg(test)]
mod tests {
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
        assert_eq!(AgentError::from(err).code, ErrorCode::PortsExhausted);
    }

    fn iface(name: &str, ip: [u8; 4], prefix: u32, broadcast: bool) -> InterfaceV4<'_> {
        let ip = Ipv4Addr::from(ip);
        let netmask = Ipv4Addr::from(u32::MAX.checked_shl(32 - prefix).unwrap_or(0));
        InterfaceV4 {
            name,
            ip,
            netmask,
            broadcast: broadcast.then(|| Ipv4Addr::from(u32::from(ip) | !u32::from(netmask))),
            point_to_point: false,
        }
    }

    #[test]
    fn vpn_tunnel_is_never_offered() {
        // macOS with a VPN: utun7 is point-to-point (/32) and listed first.
        let addresses = rank_lan_addresses([
            iface("lo0", [127, 0, 0, 1], 8, false),
            iface("utun7", [10, 0, 0, 2], 32, false),
            iface("en0", [192, 168, 3, 53], 24, true),
        ]);
        assert_eq!(addresses, [Ipv4Addr::new(192, 168, 3, 53)]);
    }

    #[test]
    fn windows_virtual_adapters_are_skipped() {
        let addresses = rank_lan_addresses([
            iface("vEthernet (WSL)", [172, 25, 160, 1], 20, true),
            iface("VirtualBox Host-Only Network", [192, 168, 56, 1], 24, true),
            iface("Wi-Fi", [172, 20, 10, 3], 28, true),
        ]);
        assert_eq!(addresses, [Ipv4Addr::new(172, 20, 10, 3)]);
    }

    #[test]
    fn other_unreachable_addresses_are_skipped() {
        let mut p2p = iface("en5", [192, 168, 9, 9], 24, true);
        p2p.point_to_point = true;
        let addresses = rank_lan_addresses([
            p2p,
            iface("en1", [169, 254, 10, 1], 16, true),
            iface("en2", [0, 0, 0, 0], 8, false),
            iface("eth0", [192, 168, 8, 8], 32, false),
            iface("docker0", [172, 17, 0, 1], 16, true),
            iface("wg0", [10, 8, 0, 1], 24, false),
        ]);
        assert!(addresses.is_empty(), "{addresses:?}");
    }

    #[test]
    fn addresses_are_ranked_by_class_then_broadcast() {
        let addresses = rank_lan_addresses([
            iface("eth3", [203, 0, 113, 7], 24, true),
            iface("eth2", [10, 1, 2, 3], 8, true),
            iface("eth1", [172, 16, 5, 5], 16, true),
            iface("en7", [192, 168, 2, 2], 24, false),
            iface("en0", [192, 168, 3, 53], 24, true),
            // The same address on two interfaces is listed once.
            iface("en8", [192, 168, 3, 53], 24, true),
        ]);
        assert_eq!(
            addresses,
            [
                Ipv4Addr::new(192, 168, 3, 53),
                Ipv4Addr::new(192, 168, 2, 2),
                Ipv4Addr::new(172, 16, 5, 5),
                Ipv4Addr::new(10, 1, 2, 3),
                Ipv4Addr::new(203, 0, 113, 7),
            ]
        );
    }
}

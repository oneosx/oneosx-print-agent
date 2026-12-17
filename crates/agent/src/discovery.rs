//! LAN printer discovery with multicast DNS (DNS-SD / Bonjour): IPP, IPPS
//! and RAW (`_pdl-datastream`) printers announce themselves and the user
//! picks one to add. Nothing is added automatically.

use std::collections::HashSet;
use std::net::IpAddr;
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use mdns_sd::{ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent};
use serde::{Deserialize, Serialize};

use crate::error::{AgentError, ErrorCode};
use crate::printers::{
    MAX_NAME_CHARS, NetworkPrinterConfig, NetworkProtocol, normalize_host, normalize_path,
};

/// How long a discovery may browse.
pub(crate) const DURATION: RangeInclusive<Duration> =
    Duration::from_secs(1)..=Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);
/// Browsed service types, most preferred first.
const SERVICES: [(&str, NetworkProtocol); 3] = [
    ("_ipps._tcp.local.", NetworkProtocol::Ipps),
    ("_ipp._tcp.local.", NetworkProtocol::Ipp),
    ("_pdl-datastream._tcp.local.", NetworkProtocol::Raw),
];

/// A printer announced on the LAN. Mirrored by `DiscoveredPrinter` in
/// `ui/src/api.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredPrinter {
    /// Announced service name, e.g. `HP LaserJet M404 (5F2A1C)`.
    pub name: String,
    /// IPv4 address when announced, else IPv6, else the mDNS host name.
    pub host: String,
    pub port: u16,
    pub protocol: NetworkProtocol,
    /// IPP resource path from the TXT record (`rp`), with a leading `/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Make and model from the TXT record (`ty`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A configured network printer has the same host, port and protocol.
    pub added: bool,
}

/// One resolved mDNS announcement.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Announcement {
    pub protocol: NetworkProtocol,
    /// Escaped full service name, e.g. `Office\.1._ipp._tcp.local.`.
    pub fullname: String,
    /// mDNS host name, e.g. `printer.local.`.
    pub hostname: String,
    pub addresses: Vec<IpAddr>,
    pub port: u16,
    /// TXT `rp`.
    pub resource: Option<String>,
    /// TXT `ty`.
    pub model: Option<String>,
}

/// Browses every printer service type for `duration`. Blocking.
///
/// Errors: `internal` when multicast DNS cannot be started.
pub(crate) fn browse(duration: Duration) -> Result<Vec<Announcement>, AgentError> {
    let daemon = ServiceDaemon::new().map_err(mdns_error)?;
    let found = collect(&daemon, duration);
    // Wait for the daemon thread to release its sockets; failing only means
    // it already stopped.
    if let Ok(stopped) = daemon.shutdown() {
        let _ = stopped.recv_timeout(SHUTDOWN_TIMEOUT);
    }
    found
}

fn collect(daemon: &ServiceDaemon, duration: Duration) -> Result<Vec<Announcement>, AgentError> {
    let receivers = SERVICES
        .iter()
        .map(|(service, protocol)| {
            daemon
                .browse(service)
                .map(|receiver| (*protocol, receiver))
                .map_err(mdns_error)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let deadline = Instant::now() + duration;
    let mut found = Vec::new();
    loop {
        for (protocol, receiver) in &receivers {
            while let Ok(event) = receiver.try_recv() {
                if let ServiceEvent::ServiceResolved(service) = event {
                    found.push(announcement(*protocol, &service));
                }
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(found);
        }
        std::thread::sleep(remaining.min(POLL_INTERVAL));
    }
}

fn announcement(protocol: NetworkProtocol, service: &ResolvedService) -> Announcement {
    let txt = |key: &str| {
        service
            .txt_properties
            .get_property_val_str(key)
            .map(str::to_owned)
    };
    Announcement {
        protocol,
        fullname: service.fullname.clone(),
        hostname: service.host.clone(),
        addresses: service.addresses.iter().map(ScopedIp::to_ip_addr).collect(),
        port: service.port,
        resource: txt("rp"),
        model: txt("ty"),
    }
}

fn mdns_error(err: mdns_sd::Error) -> AgentError {
    AgentError::new(
        ErrorCode::Internal,
        format!("multicast DNS is not available: {err}"),
    )
}

/// Turns announcements into one entry per printer service: duplicates (the
/// same service seen on several interfaces) collapse, an `ipp` service is
/// dropped when the same host offers `ipps`, and entries are marked when
/// already configured. Sorted by name.
pub(crate) fn merge(
    found: Vec<Announcement>,
    configured: &[NetworkPrinterConfig],
) -> Vec<DiscoveredPrinter> {
    let mut printers: Vec<DiscoveredPrinter> = Vec::new();
    for announcement in found {
        let Some(host) = pick_host(&announcement.addresses, &announcement.hostname) else {
            continue;
        };
        if announcement.port == 0 {
            continue;
        }
        let path = if announcement.protocol.is_ipp() {
            announcement.resource.as_deref().and_then(resource_path)
        } else {
            None
        };
        let model = announcement
            .model
            .as_deref()
            .map(clean_text)
            .filter(|model| !model.is_empty());
        if let Some(existing) = printers.iter_mut().find(|p| {
            p.host == host && p.port == announcement.port && p.protocol == announcement.protocol
        }) {
            if existing.path.is_none() {
                existing.path = path;
            }
            if existing.model.is_none() {
                existing.model = model;
            }
            continue;
        }
        let name = display_name(&announcement.fullname).unwrap_or_else(|| host.clone());
        printers.push(DiscoveredPrinter {
            name,
            host,
            port: announcement.port,
            protocol: announcement.protocol,
            path,
            model,
            added: false,
        });
    }
    let secure: HashSet<String> = printers
        .iter()
        .filter(|p| p.protocol == NetworkProtocol::Ipps)
        .map(|p| p.host.clone())
        .collect();
    printers.retain(|p| !(p.protocol == NetworkProtocol::Ipp && secure.contains(&p.host)));
    for printer in &mut printers {
        printer.added = configured.iter().any(|c| {
            c.host == printer.host && c.port == printer.port && c.protocol == printer.protocol
        });
    }
    let rank = |protocol: NetworkProtocol| {
        SERVICES
            .iter()
            .position(|(_, p)| *p == protocol)
            .unwrap_or(SERVICES.len())
    };
    printers.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| rank(a.protocol).cmp(&rank(b.protocol)))
            .then_with(|| a.host.cmp(&b.host))
            .then_with(|| a.port.cmp(&b.port))
    });
    printers
}

/// The address to store for a printer: a routable IPv4 address first, then
/// a link-local IPv4, then a global IPv6 (link-local IPv6 needs a zone the
/// configuration cannot hold), then the mDNS host name.
fn pick_host(addresses: &[IpAddr], hostname: &str) -> Option<String> {
    let rank = |ip: &IpAddr| match ip {
        IpAddr::V4(v4) if v4.is_loopback() || v4.is_unspecified() || v4.is_multicast() => None,
        IpAddr::V4(v4) if v4.is_link_local() => Some(1),
        IpAddr::V4(_) => Some(0),
        IpAddr::V6(v6)
            if v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unicast_link_local() =>
        {
            None
        }
        IpAddr::V6(_) => Some(2),
    };
    let best = addresses
        .iter()
        .filter_map(|ip| rank(ip).map(|rank| (rank, *ip)))
        .min()
        .map(|(_, ip)| ip.to_string());
    let candidate = best.unwrap_or_else(|| hostname.trim_end_matches('.').to_owned());
    normalize_host(&candidate).ok()
}

/// The readable instance name, without control characters, cut to the
/// length a printer name may have.
fn display_name(fullname: &str) -> Option<String> {
    let name = clean_text(&mdns_sd::instance_name_unescaped(fullname));
    (!name.is_empty()).then(|| {
        name.chars()
            .take(MAX_NAME_CHARS)
            .collect::<String>()
            .trim()
            .to_owned()
    })
}

fn clean_text(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

/// TXT `rp` (`ipp/print`) as an IPP path (`/ipp/print`).
fn resource_path(resource: &str) -> Option<String> {
    let resource = resource.trim().trim_start_matches('/');
    normalize_path(NetworkProtocol::Ipp, Some(&format!("/{resource}")))
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;
    use crate::model::PrinterProfile;

    fn found(
        protocol: NetworkProtocol,
        fullname: &str,
        addresses: &[IpAddr],
        port: u16,
    ) -> Announcement {
        Announcement {
            protocol,
            fullname: fullname.to_owned(),
            hostname: "printer.local.".to_owned(),
            addresses: addresses.to_vec(),
            port,
            resource: Some("ipp/print".to_owned()),
            model: Some("HP LaserJet M404".to_owned()),
        }
    }

    const LAN: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 30));
    const LINK_LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::new(169, 254, 3, 4));
    const V6_GLOBAL: IpAddr = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 7));
    const V6_LINK_LOCAL: IpAddr = IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 7));

    #[test]
    fn announcements_map_to_printers() {
        let mut raw = found(
            NetworkProtocol::Raw,
            "Label\\.Printer._pdl-datastream._tcp.local.",
            &[V6_LINK_LOCAL, LAN],
            9100,
        );
        raw.model = Some("  ".to_owned());
        let printers = merge(
            vec![
                found(
                    NetworkProtocol::Ipp,
                    "Office._ipp._tcp.local.",
                    &[V6_GLOBAL, LAN],
                    631,
                ),
                raw,
            ],
            &[],
        );
        assert_eq!(
            printers,
            vec![
                DiscoveredPrinter {
                    name: "Label.Printer".to_owned(),
                    host: "192.168.1.30".to_owned(),
                    port: 9100,
                    protocol: NetworkProtocol::Raw,
                    path: None,
                    model: None,
                    added: false,
                },
                DiscoveredPrinter {
                    name: "Office".to_owned(),
                    host: "192.168.1.30".to_owned(),
                    port: 631,
                    protocol: NetworkProtocol::Ipp,
                    path: Some("/ipp/print".to_owned()),
                    model: Some("HP LaserJet M404".to_owned()),
                    added: false,
                },
            ]
        );
        assert_eq!(
            serde_json::to_value(&printers[0]).unwrap(),
            serde_json::json!({
                "name": "Label.Printer",
                "host": "192.168.1.30",
                "port": 9100,
                "protocol": "raw",
                "added": false
            })
        );
    }

    #[test]
    fn host_prefers_routable_ipv4() {
        assert_eq!(
            pick_host(&[V6_GLOBAL, LINK_LOCAL, LAN], "x.local.").as_deref(),
            Some("192.168.1.30")
        );
        assert_eq!(
            pick_host(&[V6_GLOBAL, LINK_LOCAL], "x.local.").as_deref(),
            Some("169.254.3.4")
        );
        assert_eq!(
            pick_host(&[V6_LINK_LOCAL, V6_GLOBAL], "x.local.").as_deref(),
            Some("2001:db8::7")
        );
        assert_eq!(
            pick_host(&[V6_LINK_LOCAL], "Printer.local.").as_deref(),
            Some("printer.local")
        );
        assert_eq!(pick_host(&[], "bad host."), None);
    }

    #[test]
    fn duplicates_collapse_and_ipps_wins_over_ipp() {
        let mut no_path = found(
            NetworkProtocol::Ipps,
            "Office._ipps._tcp.local.",
            &[LAN],
            631,
        );
        no_path.resource = None;
        no_path.model = None;
        let printers = merge(
            vec![
                found(NetworkProtocol::Ipp, "Office._ipp._tcp.local.", &[LAN], 631),
                no_path,
                // The same service again, seen on another interface.
                found(
                    NetworkProtocol::Ipps,
                    "Office._ipps._tcp.local.",
                    &[LAN],
                    631,
                ),
                // Another printer offering only ipp is kept.
                found(
                    NetworkProtocol::Ipp,
                    "Lobby._ipp._tcp.local.",
                    &[IpAddr::V4(Ipv4Addr::new(192, 168, 1, 31))],
                    631,
                ),
            ],
            &[],
        );
        let summary: Vec<_> = printers
            .iter()
            .map(|p| {
                (
                    p.name.as_str(),
                    p.protocol,
                    p.path.as_deref(),
                    p.model.is_some(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("Lobby", NetworkProtocol::Ipp, Some("/ipp/print"), true),
                ("Office", NetworkProtocol::Ipps, Some("/ipp/print"), true),
            ]
        );
    }

    #[test]
    fn configured_printers_are_marked() {
        let configured = NetworkPrinterConfig {
            id: "net-0123456789ab".to_owned(),
            name: "Office".to_owned(),
            host: "192.168.1.30".to_owned(),
            port: 631,
            protocol: NetworkProtocol::Ipp,
            path: Some("/ipp/print".to_owned()),
            tls_pin: None,
            profile: PrinterProfile::default(),
            peer: None,
            remote_printer: None,
        };
        let printers = merge(
            vec![
                found(NetworkProtocol::Ipp, "Office._ipp._tcp.local.", &[LAN], 631),
                found(
                    NetworkProtocol::Raw,
                    "Office._pdl-datastream._tcp.local.",
                    &[LAN],
                    9100,
                ),
            ],
            &[configured],
        );
        let added: Vec<_> = printers.iter().map(|p| (p.protocol, p.added)).collect();
        assert_eq!(
            added,
            [(NetworkProtocol::Ipp, true), (NetworkProtocol::Raw, false)]
        );
    }

    #[test]
    fn names_and_paths_are_sanitized() {
        let mut odd = found(
            NetworkProtocol::Ipp,
            &format!("{}\u{7}._ipp._tcp.local.", "長".repeat(80)),
            &[LAN],
            631,
        );
        odd.resource = Some("/printers/a b".to_owned());
        let printers = merge(vec![odd], &[]);
        assert_eq!(printers[0].name.chars().count(), MAX_NAME_CHARS);
        assert!(!printers[0].name.contains('\u{7}'));
        assert_eq!(printers[0].path, None);
        assert_eq!(resource_path("").as_deref(), Some("/"));
        assert_eq!(resource_path("/ipp/print").as_deref(), Some("/ipp/print"));
        let mut nameless = found(
            NetworkProtocol::Raw,
            "._pdl-datastream._tcp.local.",
            &[LAN],
            9100,
        );
        nameless.resource = None;
        assert_eq!(merge(vec![nameless], &[])[0].name, "192.168.1.30");
        // Port 0 cannot be printed to.
        assert!(
            merge(
                vec![found(NetworkProtocol::Ipp, "x._ipp._tcp.local.", &[LAN], 0)],
                &[]
            )
            .is_empty()
        );
    }
}

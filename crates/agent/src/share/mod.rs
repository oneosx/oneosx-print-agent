//! Sharing printers on the LAN as AirPrint / Mopria (IPP Everywhere)
//! printers: an IPP server at `/ipp/print/<printer id>` on the agent's
//! HTTP listener, answering only while LAN access runs and only for
//! printers the user shared, plus their multicast DNS advertisement.
//!
//! Jobs enter the normal queue as [`Source::Shared`]; raster documents are
//! decoded and wrapped into PDFs at their own resolution so they print at
//! actual size with the printer's calibration.

mod ipp;
mod mdns;
pub(crate) mod raster;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Instant, SystemTime};

use axum::body::Bytes;
use axum::http::HeaderMap;
use axum::http::header::{CONTENT_TYPE, HOST};
use tokio::sync::broadcast::error::RecvError;

use crate::agent::{Inner, ServiceState, lock};
use crate::error::{AgentError, ErrorCode};
use crate::events::Event;
use crate::ipp::codec::Message;
use crate::printers::{NetworkProtocol, Printer};

/// IPP requests carry whole documents.
pub(crate) const MAX_REQUEST_BYTES: usize = crate::http::MAX_JOB_BODY_BYTES;
/// Suffix of every advertised service name.
const INSTANCE_SUFFIX: &str = " (oneosx)";
/// Longest DNS-SD instance name.
const MAX_INSTANCE_BYTES: usize = 63;
/// `printer-icons`: the app icon, 128 x 128.
pub(crate) const ICON_PATH: &str = "/ipp/icon.png";
const ICON: &[u8] = include_bytes!("icon.png");

/// For `skip_serializing_if`.
pub(crate) fn is_false(value: &bool) -> bool {
    !*value
}

/// State of printer sharing, owned by [`Inner`]. Lock order: `advertiser`
/// → the agent's `config`, `service` and `printers`; `jobs` → the agent's
/// job store.
pub(crate) struct Share {
    up_since: Instant,
    started_at: SystemTime,
    jobs: Mutex<ipp::Jobs>,
    advertiser: Mutex<mdns::Advertiser>,
    /// Set on shutdown: nothing is advertised again.
    stopped: AtomicBool,
    /// This computer's name (`printer-location`, Bonjour `note`).
    location: LazyLock<String>,
}

impl Default for Share {
    fn default() -> Self {
        Self {
            up_since: Instant::now(),
            started_at: SystemTime::now(),
            jobs: Mutex::default(),
            advertiser: Mutex::default(),
            stopped: AtomicBool::new(false),
            location: LazyLock::new(|| crate::peer::host_name().unwrap_or_default()),
        }
    }
}

/// `Host` of an IPP request: an IP literal, `localhost` or a multicast DNS
/// name (`*.local`), optionally with a port. Other names are refused so a
/// DNS name rebound to this computer cannot reach shared printers.
pub(crate) fn host_allowed(host: &str) -> bool {
    if crate::access::host_allowed(host) {
        return true;
    }
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    let port_ok = port.is_none_or(|port| {
        !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
    });
    let name = name.strip_suffix('.').unwrap_or(name);
    let Some(label) = name
        .len()
        .checked_sub(".local".len())
        .filter(|&at| name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(".local"))
        .map(|at| &name[..at])
    else {
        return false;
    };
    port_ok
        && !label.is_empty()
        && label.split('.').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        })
}

/// Answers an IPP request for shared printer `id`. `client` is the TCP
/// peer; `None` (not a network request) finds no printer.
///
/// Errors: `forbidden_host` for a `Host` other than an IP literal,
/// `localhost` or a `.local` name; `bad_request` unless the body is
/// `application/ipp`. Everything else is an IPP answer.
pub(crate) async fn serve(
    inner: Arc<Inner>,
    client: Option<IpAddr>,
    id: String,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<Vec<u8>, AgentError> {
    let host = check_host(headers)?.to_owned();
    let is_ipp = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/ipp"));
    if !is_ipp {
        return Err(AgentError::new(
            ErrorCode::BadRequest,
            "Content-Type must be application/ipp",
        ));
    }
    tokio::task::spawn_blocking(move || handle(&inner, client, &id, &host, body))
        .await
        .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))
}

/// The icon of shared printers (`printer-icons`), PNG.
/// Errors: `forbidden_host` like [`serve`].
pub(crate) fn icon(headers: &HeaderMap) -> Result<&'static [u8], AgentError> {
    check_host(headers)?;
    Ok(ICON)
}

fn check_host(headers: &HeaderMap) -> Result<&str, AgentError> {
    headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .filter(|host| host_allowed(host))
        .ok_or_else(|| {
            AgentError::new(
                ErrorCode::ForbiddenHost,
                "the Host header must be an IP address, localhost or a .local name",
            )
        })
}

/// Decodes and answers one request. Blocking.
fn handle(
    inner: &Arc<Inner>,
    client: Option<IpAddr>,
    id: &str,
    host: &str,
    body: Bytes,
) -> Vec<u8> {
    let (message, offset) = match Message::decode(&body) {
        Ok(decoded) => decoded,
        Err(err) => {
            let version = (
                body.first().copied().unwrap_or(2),
                body.get(1).copied().unwrap_or(0),
            );
            let request_id = body
                .get(4..8)
                .map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
            return ipp::status_only(
                version,
                request_id,
                ipp::BAD_REQUEST,
                &format!("malformed IPP request: {err}"),
            );
        }
    };
    if let Err((status, text)) = ipp::check_request(&message) {
        return ipp::status_only(message.version, message.request_id, status, text);
    }
    let printer = client.and_then(|_| inner.shared_printer(id));
    let (Some(client), Some(printer)) = (client.map(|ip| ip.to_canonical()), printer) else {
        return ipp::status_only(
            message.version,
            message.request_id,
            ipp::NOT_FOUND,
            "no such printer",
        );
    };
    let description = inner.share_description(&printer);
    let context = ipp::Context {
        inner,
        description,
        client,
        printer_uri: format!("ipp://{host}/ipp/print/{}", printer.id),
        http_base: format!("http://{host}"),
        up_since_date: ipp::date_time(inner.share.started_at),
        location: inner.share_location().to_owned(),
        up_since: inner.share.up_since,
        jobs: &inner.share.jobs,
        printer,
    };
    context.handle(&message, body.slice(offset..))
}

impl Inner {
    /// A printer shared while LAN access runs and able to print documents.
    fn shared_printer(&self, id: &str) -> Option<Printer> {
        if !matches!(
            *lock(&self.service),
            ServiceState::Running { lan: true, .. }
        ) {
            return None;
        }
        self.printer_list()
            .into_iter()
            .find(|printer| printer.id == id && is_active_share(printer))
    }

    fn share_description(&self, printer: &Printer) -> ipp::Description {
        let install_id = lock(&self.config).install_id.clone().unwrap_or_default();
        ipp::Description::new(printer, self.capabilities(&printer.id).ok(), &install_id)
    }

    fn share_location(&self) -> &str {
        &self.share.location
    }

    /// Shares or stops sharing a printer; see [`crate::Agent::set_printer_shared`].
    pub(crate) fn set_printer_shared(&self, id: &str, shared: bool) -> Result<Printer, AgentError> {
        let printer = self
            .printer_list()
            .into_iter()
            .find(|printer| printer.id == id)
            .ok_or_else(|| {
                AgentError::new(ErrorCode::PrinterNotFound, format!("no printer {id:?}"))
            })?;
        if shared && let Some(error) = document_error(&printer) {
            return Err(error);
        }
        self.update_config(|config| {
            if shared {
                config.shared_printers.insert(id.to_owned());
            } else {
                config.shared_printers.remove(id);
            }
            Ok(())
        })?;
        tracing::info!(printer = %id, shared, "printer sharing changed");
        self.publish_printers();
        self.advertise_shared();
        self.printer_list()
            .into_iter()
            .find(|printer| printer.id == id)
            .ok_or_else(|| {
                AgentError::new(ErrorCode::PrinterNotFound, format!("no printer {id:?}"))
            })
    }

    /// Brings the multicast DNS advertisement in line with the shared
    /// printers, their names and capabilities, and the LAN listener.
    /// Blocking (capabilities may be read).
    pub(crate) fn advertise_shared(&self) {
        if self.share.stopped.load(Ordering::Acquire) {
            return;
        }
        // Computed under the lock so concurrent calls apply in order; the
        // flag is checked again so a concurrent shutdown wins.
        let mut advertiser = lock(&self.share.advertiser);
        if !self.share.stopped.load(Ordering::Acquire) {
            advertiser.apply(self.wanted_adverts());
        }
    }

    fn wanted_adverts(&self) -> BTreeMap<String, mdns::Advert> {
        let ServiceState::Running { port, lan: true } = *lock(&self.service) else {
            return BTreeMap::new();
        };
        let install_id = lock(&self.config).install_id.clone().unwrap_or_default();
        let host = format!("oneosx-{}.local.", install_id.get(..8).unwrap_or("agent"));
        let location = self.share_location().to_owned();
        let mut names = HashSet::new();
        self.printer_list()
            .into_iter()
            .filter(is_active_share)
            .map(|printer| {
                let description = self.share_description(&printer);
                let instance = instance_name(&printer.name, &mut names);
                let advert = mdns::Advert {
                    instance,
                    host: host.clone(),
                    port,
                    txt: txt_record(&printer, &description, &location),
                };
                (printer.id, advert)
            })
            .collect()
    }

    /// Withdraws every advertisement for good (the process is exiting).
    /// Blocking, at most about a second; later calls do nothing.
    pub(crate) fn stop_sharing(&self) {
        let mut advertiser = lock(&self.share.advertiser);
        if !self.share.stopped.swap(true, Ordering::AcqRel) {
            advertiser.withdraw();
        }
    }

    #[cfg(test)]
    pub(crate) fn shared_adverts(&self) -> BTreeMap<String, mdns::Advert> {
        lock(&self.share.advertiser).adverts()
    }
}

/// Why a printer cannot print the documents shared printers receive: a RAW
/// network printer needs a command language and its media first.
fn document_error(printer: &Printer) -> Option<AgentError> {
    if printer.protocol != Some(NetworkProtocol::Raw) {
        return None;
    }
    crate::printers::raw_document_error(&printer.profile).map(|error| {
        let message = if error.code == ErrorCode::MediaRequired {
            "set the paper size (loaded label or roll) in the printer profile before sharing it"
        } else {
            "set the printer's command language before sharing it"
        };
        AgentError::new(error.code, message)
    })
}

/// A shared printer that can print documents. A share whose printer lost
/// that ability (its media was removed) is paused: not advertised and not
/// found, until the profile is fixed.
fn is_active_share(printer: &Printer) -> bool {
    printer.shared && document_error(printer).is_none()
}

/// `<printer name> (oneosx)`, cut to 63 bytes and unique among `taken`.
fn instance_name(printer: &str, taken: &mut HashSet<String>) -> String {
    let mut n = 1u32;
    loop {
        let suffix = if n == 1 {
            INSTANCE_SUFFIX.to_owned()
        } else {
            format!(" {n}{INSTANCE_SUFFIX}")
        };
        let base = mdns::truncate(printer, MAX_INSTANCE_BYTES - suffix.len()).trim_end();
        let name = format!("{base}{suffix}");
        if taken.insert(name.to_lowercase()) {
            return name;
        }
        n += 1;
    }
}

/// TXT keys of the Bonjour Printing specification (AirPrint).
fn txt_record(
    printer: &Printer,
    description: &ipp::Description,
    location: &str,
) -> Vec<(&'static str, String)> {
    let flag = |on: bool| if on { "T" } else { "F" }.to_owned();
    let pdl: Vec<&str> = ipp::Description::formats().collect();
    vec![
        ("txtvers", "1".to_owned()),
        ("qtotal", "1".to_owned()),
        ("rp", format!("ipp/print/{}", printer.id)),
        ("ty", ipp::MAKE_AND_MODEL.to_owned()),
        ("note", mdns::truncate(location, 200).to_owned()),
        ("product", format!("({})", ipp::MAKE_AND_MODEL)),
        ("pdl", pdl.join(",")),
        ("URF", description.urf().join(",")),
        ("Color", flag(description.color)),
        ("Duplex", flag(description.duplex)),
        (
            "UUID",
            description
                .uuid
                .strip_prefix("urn:uuid:")
                .unwrap_or(&description.uuid)
                .to_owned(),
        ),
        (
            "kind",
            if description.label {
                "label"
            } else {
                "document"
            }
            .to_owned(),
        ),
        ("priority", "50".to_owned()),
        ("air", "none".to_owned()),
    ]
}

/// Re-advertises shared printers whenever the printer list or the HTTP
/// service changes, until the agent goes away.
pub(crate) fn spawn(inner: &Arc<Inner>) {
    let mut events = inner.subscribe();
    let weak = Arc::downgrade(inner);
    let advertise = move || {
        if let Some(inner) = weak.upgrade() {
            // Reading capabilities may block.
            drop(tokio::task::spawn_blocking(move || {
                inner.advertise_shared()
            }));
        }
    };
    advertise();
    inner.runtime.spawn(async move {
        loop {
            match events.recv().await {
                Ok(Event::Printers { .. } | Event::Service { .. }) | Err(RecvError::Lagged(_)) => {
                    advertise();
                }
                Ok(_) => {}
                Err(RecvError::Closed) => return,
            }
        }
    });
}

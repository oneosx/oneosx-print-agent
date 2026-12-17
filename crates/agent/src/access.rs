//! Access control: who may submit jobs over HTTP.
//!
//! Browser pages on this computer are identified by `Origin` and must be
//! approved on the desktop; phones and apps pair once and then use a bearer
//! token. See the README for the decision table.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::http::header::{AUTHORIZATION, HOST, ORIGIN};
use axum::http::{HeaderMap, HeaderValue};
use qrcode::QrCode;
use qrcode::render::svg;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::agent::{Inner, ServiceState, lock};
use crate::bluetooth::BluetoothStatus;
use crate::clock;
use crate::config::StoredDevice;
use crate::error::{AgentError, ErrorCode};
use crate::events::Event;
use crate::ids;
use crate::job::Source;
use crate::server;

/// How long `POST /authorize` waits for the desktop decision.
pub(crate) const ORIGIN_DECISION_TIMEOUT: Duration = Duration::from_secs(120);
/// A denied origin is refused without a new prompt for this long.
pub(crate) const DENIAL_MEMORY: Duration = Duration::from_secs(10 * 60);
pub(crate) const PAIRING_TTL: Duration = Duration::from_secs(10 * 60);
/// Outstanding pairing codes; creating more drops the oldest.
const MAX_PAIRINGS: usize = 16;
const MAX_DEVICE_NAME_CHARS: usize = 64;
const DEFAULT_DEVICE_NAME: &str = "Device";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovedOrigin {
    pub origin: String,
    pub approved_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OriginRequest {
    pub id: String,
    pub origin: String,
    pub requested_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: String,
    pub name: String,
    pub paired_at: String,
    /// Paired over the cloud relay.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub relay: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pairing {
    /// One-time code, 22 chars base64url.
    pub code: String,
    /// `http://<lan-ipv4>:<port>/m/#pair=<code>`, while LAN access works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Name the agent advertises over Bluetooth, while it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bluetooth_name: Option<String>,
    /// Standalone SVG document with a QR code of `url`, or without LAN of
    /// `oneosx-print://pair?code=<code>&bt=<bluetoothName>`.
    pub qr_svg: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Allow,
    Deny,
    Timeout,
}

#[derive(Debug)]
struct PendingRequest {
    request: OriginRequest,
    decision: watch::Sender<Option<Decision>>,
}

#[derive(Debug)]
struct PendingPairing {
    code: String,
    expires: Instant,
}

/// A relay pairing link waiting for its pair envelope.
struct PendingRelayPairing {
    /// `pairingId` of the code.
    id: String,
    code: String,
    /// The agent's ephemeral key of this pairing.
    key: crate::relay::crypto::AgentKey,
    expires: Instant,
}

impl std::fmt::Debug for PendingRelayPairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The code and the key are secrets.
        f.debug_struct("PendingRelayPairing")
            .field("id", &self.id)
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

/// Volatile access state; approved origins and devices live in the config.
#[derive(Debug, Default)]
pub(crate) struct AccessState {
    pending: Vec<PendingRequest>,
    denials: HashMap<String, Instant>,
    pairings: Vec<PendingPairing>,
    relay_pairings: Vec<PendingRelayPairing>,
}

/// `Host` must be an IP literal or `localhost`, optionally with a port, so a
/// DNS name rebound to this machine cannot reach protected endpoints.
pub(crate) fn host_allowed(host: &str) -> bool {
    let valid_port = |port: &str| {
        !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
    };
    if let Some(rest) = host.strip_prefix('[') {
        let Some((ip, after)) = rest.split_once(']') else {
            return false;
        };
        return ip.parse::<Ipv6Addr>().is_ok()
            && (after.is_empty() || after.strip_prefix(':').is_some_and(valid_port));
    }
    let (name, port) = match host.split_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    port.is_none_or(valid_port)
        && (name.eq_ignore_ascii_case("localhost") || name.parse::<Ipv4Addr>().is_ok())
}

/// Normalizes an `Origin` to lowercase `scheme://host[:port]`, dropping the
/// scheme's default port.
///
/// Errors: `origin_not_authorized` for the opaque `null` origin (never
/// approvable), `bad_request` for anything malformed.
pub(crate) fn normalize_origin(raw: &str) -> Result<String, AgentError> {
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("null") {
        return Err(AgentError::new(
            ErrorCode::OriginNotAuthorized,
            "opaque (null) origins cannot be approved",
        ));
    }
    let invalid = || AgentError::new(ErrorCode::BadRequest, format!("malformed origin {raw:?}"));
    let (scheme, authority) = raw.split_once("://").ok_or_else(invalid)?;
    let scheme = scheme.to_ascii_lowercase();
    let scheme_ok = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if !scheme_ok {
        return Err(invalid());
    }
    let authority = authority.to_ascii_lowercase();
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (ip, after) = rest.split_once(']').ok_or_else(invalid)?;
        let ip: Ipv6Addr = ip.parse().map_err(|_| invalid())?;
        let port = match after {
            "" => None,
            _ => Some(after.strip_prefix(':').ok_or_else(invalid)?),
        };
        (format!("[{ip}]"), port)
    } else {
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority.as_str(), None),
        };
        let host_ok = !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'));
        if !host_ok {
            return Err(invalid());
        }
        (host.to_owned(), port)
    };
    let port = match port {
        None => None,
        Some(port) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            Some(port.parse::<u16>().map_err(|_| invalid())?)
        }
        Some(_) => return Err(invalid()),
    };
    let default_port = match scheme.as_str() {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    };
    Ok(match port.filter(|&p| Some(p) != default_port) {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

fn parse_bearer(value: &HeaderValue) -> Option<&str> {
    let (scheme, token) = value.to_str().ok()?.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

fn is_loopback(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

fn normalize_device_name(name: Option<&str>) -> Result<String, AgentError> {
    let name = name.map(str::trim).unwrap_or_default();
    if name.is_empty() {
        return Ok(DEFAULT_DEVICE_NAME.to_owned());
    }
    if name.chars().count() > MAX_DEVICE_NAME_CHARS {
        return Err(AgentError::new(
            ErrorCode::BadRequest,
            format!("deviceName must be at most {MAX_DEVICE_NAME_CHARS} characters"),
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(AgentError::new(
            ErrorCode::BadRequest,
            "deviceName must not contain control characters",
        ));
    }
    Ok(name.to_owned())
}

pub(crate) fn qr_svg(url: &str) -> Result<String, AgentError> {
    let code = QrCode::new(url.as_bytes()).map_err(|err| {
        AgentError::new(ErrorCode::Internal, format!("cannot build QR code: {err}"))
    })?;
    Ok(code
        .render::<svg::Color<'_>>()
        .min_dimensions(256, 256)
        .quiet_zone(true)
        .build())
}

fn public_device(device: &StoredDevice) -> Device {
    Device {
        id: device.id.clone(),
        name: device.name.clone(),
        paired_at: device.paired_at.clone(),
        relay: device.relay_key.is_some(),
    }
}

impl Inner {
    /// Decides the source of a request to a protected endpoint.
    ///
    /// Errors: `forbidden_host`, `unauthorized`, `origin_not_authorized`.
    pub(crate) fn authenticate(
        &self,
        headers: &HeaderMap,
        peer: Option<IpAddr>,
    ) -> Result<Source, AgentError> {
        let host_ok = headers
            .get(HOST)
            .and_then(|host| host.to_str().ok())
            .is_some_and(host_allowed);
        if !host_ok {
            return Err(AgentError::new(
                ErrorCode::ForbiddenHost,
                "the Host header must be an IP address or localhost",
            ));
        }
        let unauthorized =
            || AgentError::new(ErrorCode::Unauthorized, "missing or invalid credentials");
        if let Some(value) = headers.get(AUTHORIZATION) {
            let token = parse_bearer(value).ok_or_else(unauthorized)?;
            let device = self.device_for_token(token).ok_or_else(unauthorized)?;
            return Ok(Source::Device {
                device_id: device.id,
                device_name: device.name,
            });
        }
        if let Some(origin) = headers.get(ORIGIN)
            && peer.is_some_and(is_loopback)
        {
            let origin = origin.to_str().ok().and_then(|o| normalize_origin(o).ok());
            return match origin {
                Some(origin) if self.origin_approved(&origin) => Ok(Source::Origin { origin }),
                _ => Err(AgentError::new(
                    ErrorCode::OriginNotAuthorized,
                    "this origin is not authorized; call POST /api/v1/authorize first",
                )),
            };
        }
        Err(unauthorized())
    }

    fn device_for_token(&self, token: &str) -> Option<StoredDevice> {
        let hash = ids::sha256_hex(token.as_bytes());
        let config = lock(&self.config);
        // Compare against every device without an early exit.
        let mut found = None;
        for device in &config.devices {
            if bool::from(device.token_sha256.as_bytes().ct_eq(hash.as_bytes())) {
                found = Some(device);
            }
        }
        found.cloned()
    }

    /// `origin` must already be normalized.
    pub(crate) fn origin_approved(&self, origin: &str) -> bool {
        lock(&self.config)
            .origins
            .iter()
            .any(|o| o.origin == origin)
    }

    /// Whether a raw `Origin` header value belongs to an approved origin.
    pub(crate) fn raw_origin_approved(&self, raw: &str) -> bool {
        normalize_origin(raw).is_ok_and(|origin| self.origin_approved(&origin))
    }

    /// Whether `source` is still approved or paired.
    pub(crate) fn still_authorized(&self, source: &Source) -> bool {
        match source {
            Source::Origin { origin } => self.origin_approved(origin),
            Source::Device { device_id, .. } => lock(&self.config)
                .devices
                .iter()
                .any(|d| &d.id == device_id),
            // Sharing a printer and opening a RAW port are the user's
            // authorization for those channels; the channel checks them per
            // request.
            Source::Local | Source::Shared { .. } | Source::RawPort { .. } => true,
        }
    }

    /// Asks the desktop to approve a normalized `origin` and waits for the
    /// answer. Concurrent calls for one origin share a single prompt.
    ///
    /// Errors: `origin_denied`, `authorization_timeout`.
    pub(crate) async fn authorize_origin(
        self: &Arc<Self>,
        origin: String,
    ) -> Result<(), AgentError> {
        let mut decision = {
            let mut access = lock(&self.access);
            // Checked under the access lock: an approval removes the pending
            // request only after it is persisted, so no prompt is duplicated.
            if self.origin_approved(&origin) {
                return Ok(());
            }
            let now = Instant::now();
            access
                .denials
                .retain(|_, at| now.duration_since(*at) < DENIAL_MEMORY);
            if access.denials.contains_key(&origin) {
                return Err(origin_denied());
            }
            match access.pending.iter().find(|p| p.request.origin == origin) {
                Some(pending) => pending.decision.subscribe(),
                None => {
                    let request = OriginRequest {
                        id: ids::origin_request_id()?,
                        origin,
                        requested_at: clock::now(),
                    };
                    let (sender, receiver) = watch::channel(None);
                    access.pending.push(PendingRequest {
                        request: request.clone(),
                        decision: sender,
                    });
                    tracing::info!(origin = %request.origin, "origin asks for authorization");
                    let inner = Arc::clone(self);
                    let id = request.id.clone();
                    self.runtime.spawn(async move {
                        tokio::time::sleep(ORIGIN_DECISION_TIMEOUT).await;
                        inner.resolve_origin_request(&id, Decision::Timeout);
                    });
                    self.emit(Event::OriginRequested { request });
                    receiver
                }
            }
        };
        let outcome = decision
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|value| *value);
        match outcome {
            Some(Decision::Allow) => Ok(()),
            Some(Decision::Deny) => Err(origin_denied()),
            Some(Decision::Timeout) | None => Err(AgentError::new(
                ErrorCode::AuthorizationTimeout,
                "nobody answered the authorization prompt in time",
            )),
        }
    }

    /// Removes a pending request and wakes its waiters.
    fn resolve_origin_request(&self, id: &str, decision: Decision) {
        let mut access = lock(&self.access);
        let Some(index) = access.pending.iter().position(|p| p.request.id == id) else {
            return;
        };
        let pending = access.pending.remove(index);
        match decision {
            Decision::Deny => {
                access
                    .denials
                    .insert(pending.request.origin.clone(), Instant::now());
            }
            Decision::Allow => {
                access.denials.remove(&pending.request.origin);
            }
            Decision::Timeout => {}
        }
        tracing::info!(origin = %pending.request.origin, ?decision, "origin request resolved");
        pending.decision.send_replace(Some(decision));
        self.emit(Event::OriginRequestResolved { id: id.to_owned() });
    }

    pub(crate) fn origin_requests(&self) -> Vec<OriginRequest> {
        lock(&self.access)
            .pending
            .iter()
            .map(|p| p.request.clone())
            .collect()
    }

    pub(crate) fn answer_origin_request(&self, id: &str, allow: bool) -> Result<(), AgentError> {
        let origin = lock(&self.access)
            .pending
            .iter()
            .find(|p| p.request.id == id)
            .map(|p| p.request.origin.clone())
            .ok_or_else(|| {
                AgentError::new(
                    ErrorCode::NotFound,
                    format!("no pending origin request {id:?}"),
                )
            })?;
        if allow {
            // Persist first; the waiters are only told once it is durable.
            let added = self.update_config(|config| {
                if config.origins.iter().any(|o| o.origin == origin) {
                    return Ok(false);
                }
                config.origins.push(ApprovedOrigin {
                    origin: origin.clone(),
                    approved_at: clock::now(),
                });
                Ok(true)
            })?;
            if added {
                self.emit(Event::Origins {
                    origins: self.origins(),
                });
            }
        }
        self.resolve_origin_request(
            id,
            if allow {
                Decision::Allow
            } else {
                Decision::Deny
            },
        );
        Ok(())
    }

    pub(crate) fn origins(&self) -> Vec<ApprovedOrigin> {
        lock(&self.config).origins.clone()
    }

    pub(crate) fn revoke_origin(&self, origin: &str) -> Result<(), AgentError> {
        let origin = normalize_origin(origin).unwrap_or_else(|_| origin.to_owned());
        self.update_config(|config| {
            let before = config.origins.len();
            config.origins.retain(|o| o.origin != origin);
            if config.origins.len() == before {
                return Err(AgentError::new(
                    ErrorCode::NotFound,
                    format!("origin {origin:?} is not approved"),
                ));
            }
            Ok(())
        })?;
        tracing::info!(%origin, "origin revoked");
        self.emit(Event::Origins {
            origins: self.origins(),
        });
        Ok(())
    }

    pub(crate) fn devices(&self) -> Vec<Device> {
        lock(&self.config)
            .devices
            .iter()
            .map(public_device)
            .collect()
    }

    pub(crate) fn revoke_device(&self, id: &str) -> Result<(), AgentError> {
        self.update_config(|config| {
            let before = config.devices.len();
            config.devices.retain(|d| d.id != id);
            if config.devices.len() == before {
                return Err(AgentError::new(
                    ErrorCode::NotFound,
                    format!("no paired device {id:?}"),
                ));
            }
            Ok(())
        })?;
        self.relay.forget_device(id);
        tracing::info!(device = %id, "device revoked");
        self.emit(Event::Devices {
            devices: self.devices(),
        });
        Ok(())
    }

    /// Creates a pairing code for the QR dialog, usable over the LAN (the
    /// phone page URL) and over Bluetooth (the advertised name), whichever
    /// is available.
    ///
    /// Errors, when Bluetooth is not advertising either: `lan_disabled`
    /// (setting off, listener not on the LAN, or no LAN IPv4 address),
    /// `listen_failed` when the service is down.
    pub(crate) fn create_pairing(&self) -> Result<Pairing, AgentError> {
        let lan = self.lan_origin();
        let bluetooth_name = match self.bluetooth_status() {
            BluetoothStatus::Advertising { name, .. } => Some(name),
            BluetoothStatus::Off
            | BluetoothStatus::Starting
            | BluetoothStatus::Unavailable { .. } => None,
        };
        let lan = match (lan, &bluetooth_name) {
            (Ok(origin), _) => Some(origin),
            (Err(_), Some(_)) => None,
            (Err(err), None) => return Err(err),
        };
        let (code, expires_at) = self.issue_pairing_code()?;
        let url = lan.map(|origin| format!("{origin}/m/#pair={code}"));
        let qr_text = match (&url, &bluetooth_name) {
            (Some(url), _) => url.clone(),
            (None, name) => format!(
                "oneosx-print://pair?code={code}&bt={}",
                name.as_deref().unwrap_or_default()
            ),
        };
        Ok(Pairing {
            qr_svg: qr_svg(&qr_text)?,
            url,
            bluetooth_name,
            code,
            expires_at,
        })
    }

    /// `http://<lan-ipv4>:<port>` of the phone page.
    ///
    /// Errors: `lan_disabled`, `listen_failed`.
    fn lan_origin(&self) -> Result<String, AgentError> {
        let lan_disabled = |message: &str| AgentError::new(ErrorCode::LanDisabled, message);
        if !lock(&self.config).lan_enabled {
            return Err(lan_disabled("LAN access is disabled"));
        }
        let port = match &*lock(&self.service) {
            ServiceState::Running { port, lan: true } => *port,
            ServiceState::Running { lan: false, .. } => {
                return Err(lan_disabled("the service is not listening on the LAN"));
            }
            ServiceState::Failed(err) => {
                return Err(AgentError::new(
                    ErrorCode::ListenFailed,
                    err.message.clone(),
                ));
            }
        };
        let ip = server::lan_addresses()
            .into_iter()
            .next()
            .ok_or_else(|| lan_disabled("this computer has no LAN IPv4 address"))?;
        Ok(format!("http://{ip}:{port}"))
    }

    /// A fresh one-time code and its RFC 3339 expiry.
    pub(crate) fn issue_pairing_code(&self) -> Result<(String, String), AgentError> {
        let code = ids::pairing_code()?;
        let expires_at = clock::rfc3339(SystemTime::now() + PAIRING_TTL);
        let mut access = lock(&self.access);
        let now = Instant::now();
        access.pairings.retain(|p| p.expires > now);
        if access.pairings.len() >= MAX_PAIRINGS {
            access.pairings.remove(0);
        }
        access.pairings.push(PendingPairing {
            code: code.clone(),
            expires: now + PAIRING_TTL,
        });
        Ok((code, expires_at))
    }

    /// Redeems a pairing code for a device token.
    ///
    /// Errors: `bad_request` (device name), `pairing_code_invalid`.
    pub(crate) fn pair(
        &self,
        code: &str,
        device_name: Option<&str>,
    ) -> Result<(String, Device), AgentError> {
        let name = normalize_device_name(device_name)?;
        {
            let mut access = lock(&self.access);
            let now = Instant::now();
            access.pairings.retain(|p| p.expires > now);
            let mut index = None;
            for (i, pairing) in access.pairings.iter().enumerate() {
                if bool::from(pairing.code.as_bytes().ct_eq(code.as_bytes())) {
                    index = Some(i);
                }
            }
            let Some(index) = index else {
                return Err(AgentError::new(
                    ErrorCode::PairingCodeInvalid,
                    "the pairing code is invalid, expired or already used",
                ));
            };
            access.pairings.remove(index);
        }
        self.add_device(name, None)
    }

    /// Stores a newly paired device with a fresh token; `relay_key` for
    /// devices paired over the relay. `name` must be normalized.
    fn add_device(
        &self,
        name: String,
        relay_key: Option<String>,
    ) -> Result<(String, Device), AgentError> {
        let token = ids::device_token()?;
        let device = StoredDevice {
            id: ids::device_id()?,
            name,
            paired_at: clock::now(),
            token_sha256: ids::sha256_hex(token.as_bytes()),
            relay_key,
        };
        let public = public_device(&device);
        self.update_config(|config| {
            config.devices.push(device);
            Ok(())
        })?;
        tracing::info!(device = %public.id, name = %public.name, relay = public.relay, "device paired");
        self.emit(Event::Devices {
            devices: self.devices(),
        });
        Ok((token, public))
    }

    /// Pairs a device over the relay (its pair envelope decrypted): like
    /// [`Self::pair`] plus the device's relay key.
    ///
    /// Errors: `bad_request` (device name).
    pub(crate) fn pair_relay_device(
        &self,
        device_name: Option<&str>,
        relay_key: String,
    ) -> Result<(String, Device), AgentError> {
        let name = normalize_device_name(device_name)?;
        self.add_device(name, Some(relay_key))
    }

    /// The relay key of a paired device, if it was paired over the relay.
    pub(crate) fn relay_device_key(&self, id: &str) -> Option<String> {
        lock(&self.config)
            .devices
            .iter()
            .find(|device| device.id == id)
            .and_then(|device| device.relay_key.clone())
    }

    /// A fresh relay pairing: its code, the agent's public key for it and
    /// the RFC 3339 expiry. At most [`MAX_PAIRINGS`] stay outstanding.
    pub(crate) fn issue_relay_pairing(&self) -> Result<(String, Vec<u8>, String), AgentError> {
        let code = ids::pairing_code()?;
        let key = crate::relay::crypto::AgentKey::generate()?;
        let public = key.public().to_vec();
        let expires_at = clock::rfc3339(SystemTime::now() + PAIRING_TTL);
        let mut access = lock(&self.access);
        let now = Instant::now();
        access.relay_pairings.retain(|p| p.expires > now);
        if access.relay_pairings.len() >= MAX_PAIRINGS {
            access.relay_pairings.remove(0);
        }
        access.relay_pairings.push(PendingRelayPairing {
            id: crate::relay::crypto::pairing_id(&code),
            code: code.clone(),
            key,
            expires: now + PAIRING_TTL,
        });
        Ok((code, public, expires_at))
    }

    /// Removes the outstanding relay pairing `pairing_id` (single use) and
    /// returns its code and key.
    pub(crate) fn take_relay_pairing(
        &self,
        pairing_id: &str,
    ) -> Option<(String, crate::relay::crypto::AgentKey)> {
        let mut access = lock(&self.access);
        let now = Instant::now();
        access.relay_pairings.retain(|p| p.expires > now);
        let mut index = None;
        for (i, pairing) in access.relay_pairings.iter().enumerate() {
            if bool::from(pairing.id.as_bytes().ct_eq(pairing_id.as_bytes())) {
                index = Some(i);
            }
        }
        let pairing = access.relay_pairings.remove(index?);
        Some((pairing.code, pairing.key))
    }

    /// Forgets outstanding relay pairings (the relay stopped or moved).
    pub(crate) fn clear_relay_pairings(&self) {
        lock(&self.access).relay_pairings.clear();
    }

    /// Forgets outstanding pairing codes (LAN and Bluetooth access are off).
    pub(crate) fn clear_pairings(&self) {
        lock(&self.access).pairings.clear();
    }
}

fn origin_denied() -> AgentError {
    AgentError::new(
        ErrorCode::OriginDenied,
        "the user denied this origin; try again later",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_check_accepts_only_ip_literals_and_localhost() {
        for ok in [
            "127.0.0.1",
            "127.0.0.1:19100",
            "192.168.1.23:19100",
            "localhost",
            "LOCALHOST:19100",
            "[::1]",
            "[::1]:19100",
        ] {
            assert!(host_allowed(ok), "{ok}");
        }
        for bad in [
            "",
            "evil.com",
            "evil.com:19100",
            "localhost.evil.com",
            "127.0.0.1.nip.io",
            "127.1",
            "[::1",
            "[evil]:1",
            "::1",
            "127.0.0.1:",
            "127.0.0.1:99999",
            "127.0.0.1:19100:1",
        ] {
            assert!(!host_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn origins_normalize_to_scheme_host_port() {
        let cases = [
            ("https://Oneosx.COM", "https://oneosx.com"),
            ("https://oneosx.com:443", "https://oneosx.com"),
            ("http://localhost:80", "http://localhost"),
            ("http://localhost:5173", "http://localhost:5173"),
            ("http://[::1]:8080", "http://[::1]:8080"),
            ("chrome-extension://abcdef", "chrome-extension://abcdef"),
        ];
        for (raw, normalized) in cases {
            assert_eq!(normalize_origin(raw).unwrap(), normalized, "{raw}");
        }
        assert_eq!(
            normalize_origin("null").unwrap_err().code,
            ErrorCode::OriginNotAuthorized
        );
        for bad in [
            "",
            "oneosx.com",
            "https://",
            "https://oneosx.com/",
            "https://user@oneosx.com",
            "https://oneosx.com:x",
            "https://oneosx.com:99999",
            "1http://oneosx.com",
        ] {
            assert_eq!(
                normalize_origin(bad).unwrap_err().code,
                ErrorCode::BadRequest,
                "{bad}"
            );
        }
    }

    #[test]
    fn bearer_parsing() {
        let parse = |s: &'static str| parse_bearer(&HeaderValue::from_static(s)).map(str::to_owned);
        assert_eq!(parse("Bearer abc").as_deref(), Some("abc"));
        assert_eq!(parse("bearer  abc ").as_deref(), Some("abc"));
        assert_eq!(parse("Basic abc"), None);
        assert_eq!(parse("Bearer "), None);
        assert_eq!(parse("Bearer"), None);
    }

    #[test]
    fn device_names() {
        assert_eq!(normalize_device_name(None).unwrap(), "Device");
        assert_eq!(normalize_device_name(Some("   ")).unwrap(), "Device");
        assert_eq!(
            normalize_device_name(Some(" iPhone 15 ")).unwrap(),
            "iPhone 15"
        );
        assert!(normalize_device_name(Some(&"x".repeat(65))).is_err());
        assert!(normalize_device_name(Some("a\u{7}")).is_err());
    }

    #[test]
    fn qr_svg_is_standalone_markup() {
        let svg = qr_svg("http://192.168.1.23:19100/m/#pair=AAAAAAAAAAAAAAAAAAAAAA").unwrap();
        assert!(svg.contains("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(svg.ends_with("</svg>"));
    }
}

#[cfg(test)]
mod flow_tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use axum::http::HeaderMap;

    use super::*;
    use crate::model::PrinterState;
    use crate::testing::{FakeSystem, TestAgent, eventually, within};

    const LOOPBACK: Option<IpAddr> = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    const LAN_PEER: Option<IpAddr> = Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 77)));

    async fn agent() -> TestAgent {
        TestAgent::start(FakeSystem::new(&[("P", PrinterState::Ready)])).await
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    fn approve(t: &TestAgent, origin: &str) {
        t.agent
            .inner()
            .update_config(|c| {
                c.origins.push(ApprovedOrigin {
                    origin: origin.to_owned(),
                    approved_at: clock::now(),
                });
                Ok(())
            })
            .unwrap();
    }

    fn paired_token(t: &TestAgent, name: &str) -> (String, Device) {
        let inner = t.agent.inner();
        let (code, _) = inner.issue_pairing_code().unwrap();
        inner.pair(&code, Some(name)).unwrap()
    }

    #[tokio::test]
    async fn authentication_decision_table() {
        let t = agent().await;
        approve(&t, "https://oneosx.com");
        let (token, device) = paired_token(&t, "iPhone");
        let inner = t.agent.inner();
        let bearer = format!("Bearer {token}");
        let code = |h: &[(&'static str, &str)], peer| {
            inner.authenticate(&headers(h), peer).map_err(|e| e.code)
        };

        // 1. Host must be an IP literal or localhost.
        assert_eq!(
            code(
                &[("host", "evil.com"), ("authorization", &bearer)],
                LOOPBACK
            ),
            Err(ErrorCode::ForbiddenHost)
        );
        assert_eq!(
            code(&[("origin", "https://oneosx.com")], LOOPBACK),
            Err(ErrorCode::ForbiddenHost)
        );
        // 2. Bearer token → device, from anywhere.
        assert_eq!(
            code(
                &[("host", "192.168.1.23:19100"), ("authorization", &bearer)],
                LAN_PEER
            ),
            Ok(Source::Device {
                device_id: device.id.clone(),
                device_name: "iPhone".to_owned()
            })
        );
        assert_eq!(
            code(
                &[
                    ("host", "127.0.0.1"),
                    ("authorization", "Bearer wrong"),
                    ("origin", "https://oneosx.com")
                ],
                LOOPBACK
            ),
            Err(ErrorCode::Unauthorized),
            "a bad token never falls back to the origin"
        );
        assert_eq!(
            code(
                &[("host", "127.0.0.1"), ("authorization", "Basic abc")],
                LOOPBACK
            ),
            Err(ErrorCode::Unauthorized)
        );
        // 3. Approved origin from loopback (v4 and v6).
        assert_eq!(
            code(
                &[
                    ("host", "localhost:19100"),
                    ("origin", "https://ONEOSX.com:443")
                ],
                LOOPBACK
            ),
            Ok(Source::Origin {
                origin: "https://oneosx.com".to_owned()
            })
        );
        assert_eq!(
            code(
                &[("host", "[::1]:19100"), ("origin", "https://oneosx.com")],
                Some(IpAddr::V6(Ipv6Addr::LOCALHOST))
            ),
            Ok(Source::Origin {
                origin: "https://oneosx.com".to_owned()
            })
        );
        assert_eq!(
            code(
                &[("host", "127.0.0.1"), ("origin", "https://other.com")],
                LOOPBACK
            ),
            Err(ErrorCode::OriginNotAuthorized)
        );
        assert_eq!(
            code(&[("host", "127.0.0.1"), ("origin", "null")], LOOPBACK),
            Err(ErrorCode::OriginNotAuthorized)
        );
        // An approved origin over the LAN does not count.
        assert_eq!(
            code(
                &[("host", "192.168.1.23"), ("origin", "https://oneosx.com")],
                LAN_PEER
            ),
            Err(ErrorCode::Unauthorized)
        );
        assert_eq!(
            code(
                &[("host", "127.0.0.1"), ("origin", "https://oneosx.com")],
                None
            ),
            Err(ErrorCode::Unauthorized)
        );
        // 4. Nothing at all.
        assert_eq!(
            code(&[("host", "127.0.0.1")], LOOPBACK),
            Err(ErrorCode::Unauthorized)
        );

        // Revoking the device invalidates its token.
        t.agent.revoke_device(&device.id).unwrap();
        assert_eq!(
            code(
                &[("host", "127.0.0.1"), ("authorization", &bearer)],
                LOOPBACK
            ),
            Err(ErrorCode::Unauthorized)
        );
        // Only the token hash is stored.
        let config = std::fs::read_to_string(t.dir.path().join("config.json")).unwrap();
        assert!(!config.contains(&token));
    }

    #[tokio::test]
    async fn approval_is_shared_by_concurrent_requests_and_persisted() {
        let t = agent().await;
        let inner = Arc::clone(t.agent.inner());
        let mut events = t.agent.subscribe();
        let first = tokio::spawn({
            let inner = Arc::clone(&inner);
            async move {
                inner
                    .authorize_origin("https://oneosx.com".to_owned())
                    .await
            }
        });
        let second = tokio::spawn({
            let inner = Arc::clone(&inner);
            async move {
                inner
                    .authorize_origin("https://oneosx.com".to_owned())
                    .await
            }
        });
        eventually("both requests to join one prompt", || {
            inner.origin_requests().len() == 1
                && inner.access.lock().unwrap().pending[0]
                    .decision
                    .receiver_count()
                    == 2
        })
        .await;
        let request = t.agent.origin_requests().remove(0);
        assert_eq!(request.origin, "https://oneosx.com");
        let Ok(Event::OriginRequested { request: announced }) = events.recv().await else {
            panic!("expected originRequested")
        };
        assert_eq!(announced, request);

        t.agent.answer_origin_request(&request.id, true).unwrap();
        assert_eq!(within(first).await.unwrap(), Ok(()));
        assert_eq!(within(second).await.unwrap(), Ok(()));
        assert!(t.agent.origin_requests().is_empty());
        assert_eq!(t.agent.origins()[0].origin, "https://oneosx.com");
        // Approved origins answer at once.
        assert_eq!(
            within(inner.authorize_origin("https://oneosx.com".to_owned())).await,
            Ok(())
        );
        assert_eq!(
            t.agent
                .answer_origin_request(&request.id, true)
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
        let saved = std::fs::read_to_string(t.dir.path().join("config.json")).unwrap();
        assert!(saved.contains("https://oneosx.com"));

        t.agent.revoke_origin("https://ONEOSX.com").unwrap();
        assert!(t.agent.origins().is_empty());
        assert_eq!(
            t.agent
                .revoke_origin("https://oneosx.com")
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
    }

    #[tokio::test(start_paused = true)]
    async fn denial_is_remembered_for_ten_minutes() {
        let t = agent().await;
        let inner = Arc::clone(t.agent.inner());
        let waiting = tokio::spawn({
            let inner = Arc::clone(&inner);
            async move { inner.authorize_origin("https://evil.com".to_owned()).await }
        });
        eventually("the prompt", || !inner.origin_requests().is_empty()).await;
        let id = inner.origin_requests()[0].id.clone();
        t.agent.answer_origin_request(&id, false).unwrap();
        assert_eq!(
            waiting.await.unwrap().unwrap_err().code,
            ErrorCode::OriginDenied
        );

        // No new prompt while the denial is remembered.
        let again = inner.authorize_origin("https://evil.com".to_owned()).await;
        assert_eq!(again.unwrap_err().code, ErrorCode::OriginDenied);
        assert!(inner.origin_requests().is_empty());

        tokio::time::advance(DENIAL_MEMORY).await;
        let retry = tokio::spawn({
            let inner = Arc::clone(&inner);
            async move { inner.authorize_origin("https://evil.com".to_owned()).await }
        });
        eventually("a new prompt", || !inner.origin_requests().is_empty()).await;
        retry.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn unanswered_prompt_times_out() {
        let t = agent().await;
        let inner = Arc::clone(t.agent.inner());
        let mut events = t.agent.subscribe();
        let started = tokio::time::Instant::now();
        let err = inner
            .authorize_origin("https://oneosx.com".to_owned())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::AuthorizationTimeout);
        assert!(started.elapsed() >= ORIGIN_DECISION_TIMEOUT);
        assert!(inner.origin_requests().is_empty());
        let mut resolved = false;
        while let Ok(event) = events.try_recv() {
            resolved |= matches!(event, Event::OriginRequestResolved { .. });
        }
        assert!(resolved, "originRequestResolved must be emitted");
        // A timeout is not a denial: the next call prompts again.
        let retry = tokio::spawn({
            let inner = Arc::clone(&inner);
            async move {
                inner
                    .authorize_origin("https://oneosx.com".to_owned())
                    .await
            }
        });
        eventually("a new prompt", || !inner.origin_requests().is_empty()).await;
        retry.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn pairing_codes_are_single_use_and_expire() {
        let t = agent().await;
        let inner = t.agent.inner();
        let (code, _) = inner.issue_pairing_code().unwrap();
        let (token, device) = inner.pair(&code, Some("  iPhone 15 ")).unwrap();
        assert_eq!(token.len(), 43);
        assert_eq!(device.name, "iPhone 15");
        assert!(device.id.starts_with("dev_"));
        assert_eq!(t.agent.devices(), vec![device]);
        assert_eq!(
            inner.pair(&code, None).unwrap_err().code,
            ErrorCode::PairingCodeInvalid
        );

        let (expiring, _) = inner.issue_pairing_code().unwrap();
        tokio::time::advance(PAIRING_TTL).await;
        assert_eq!(
            inner.pair(&expiring, None).unwrap_err().code,
            ErrorCode::PairingCodeInvalid
        );
        assert_eq!(
            inner.pair("AAAAAAAAAAAAAAAAAAAAAA", None).unwrap_err().code,
            ErrorCode::PairingCodeInvalid
        );
        // A bad device name does not burn the code.
        let (code, _) = inner.issue_pairing_code().unwrap();
        assert_eq!(
            inner.pair(&code, Some(&"x".repeat(65))).unwrap_err().code,
            ErrorCode::BadRequest
        );
        assert_eq!(inner.pair(&code, None).unwrap().1.name, "Device");
    }

    #[tokio::test]
    async fn pairing_requires_lan_access() {
        let t = agent().await;
        assert_eq!(
            t.agent.create_pairing().unwrap_err().code,
            ErrorCode::LanDisabled
        );
    }
}

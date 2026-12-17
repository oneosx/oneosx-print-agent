//! Cloud relay, agent side: the agent keeps a WebSocket open to a relay
//! (`relay/` in this repository is the reference server), receives
//! end-to-end encrypted envelopes from phones and backends through it and
//! answers them. Requests run through the same router as HTTP and
//! Bluetooth ([`crate::tunnel`]), so authorization, validation and the job
//! queue are shared. The wire protocol is specified in the M6 contract and
//! `docs/relay.md`; the JS SDK implements the client side.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::agent::{Inner, lock};
use crate::config::StoredDevice;
use crate::error::{AgentError, ErrorCode};
use crate::events::Event;

mod connection;
pub(crate) mod crypto;
mod handler;
#[cfg(test)]
mod tests;

/// Requests and pairings older or newer than this are refused.
const MAX_CLOCK_SKEW: Duration = Duration::from_secs(5 * 60);
/// Request ids are remembered per device for this long.
const REPLAY_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Remembered request ids per device; more within the window are refused
/// with `rate_limited`.
const MAX_SEEN_PER_DEVICE: usize = 8192;

/// Mirrored by `RelayInfo` in `ui/src/api.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayInfo {
    /// Relay base URL, e.g. `https://relay.example.com`.
    pub url: Option<String>,
    pub enabled: bool,
    pub status: RelayStatus,
}

/// Mirrored by `RelayStatus` in `ui/src/api.ts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum RelayStatus {
    /// Disabled or no URL.
    #[default]
    Off,
    /// (Re)connecting, with backoff.
    Connecting,
    Connected {
        agent_id: String,
    },
    /// The last connection error; it keeps retrying (then `Connecting`
    /// again).
    Failed {
        error: AgentError,
    },
}

/// Mirrored by `RelayPairing` in `ui/src/api.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayPairing {
    /// `{base}/m/#relay={agentId}&code={code}&key={agentPub}`; also the QR
    /// content.
    pub link: String,
    pub qr_svg: String,
    /// RFC 3339.
    pub expires_at: String,
}

/// Stored relay settings and identity.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RelayConfig {
    /// Normalized base URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enabled: bool,
    /// 32 random bytes, base64url: the agent's relay identity (`agentId`
    /// derives from it) and its credential towards the relay. Created when
    /// a URL is first set and kept afterwards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

impl RelayConfig {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn secret_bytes(&self) -> Option<[u8; 32]> {
        crypto::from_b64u_array(self.secret.as_deref()?)
    }
}

impl std::fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayConfig")
            .field("url", &self.url)
            .field("enabled", &self.enabled)
            .field("secret", &self.secret.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Drops relay settings and device keys a hand-edited file may have broken.
pub(crate) fn sanitize(relay: &mut RelayConfig, devices: &mut [StoredDevice]) {
    if let Some(url) = &relay.url
        && normalize_url(url).ok().as_ref() != Some(url)
    {
        tracing::error!(%url, "dropping invalid relay URL from the configuration");
        relay.url = None;
    }
    if relay.secret.is_some() && relay.secret_bytes().is_none() {
        tracing::error!("dropping invalid relay secret from the configuration");
        relay.secret = None;
    }
    for device in devices {
        if let Some(key) = &device.relay_key
            && crypto::from_b64u_array::<32>(key).is_none()
        {
            tracing::error!(device = %device.id, "dropping invalid relay key from the configuration");
            device.relay_key = None;
        }
    }
}

/// A relay base URL split into its parts.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RelayUrl {
    tls: bool,
    /// Lowercase; IPv6 literals without brackets.
    host: String,
    port: u16,
    /// Empty or `/…` without a trailing slash.
    path: String,
}

impl RelayUrl {
    /// Errors: `bad_request`.
    fn parse(raw: &str) -> Result<Self, AgentError> {
        let invalid =
            |why: &str| AgentError::new(ErrorCode::BadRequest, format!("invalid relay URL: {why}"));
        let raw = raw.trim();
        let (scheme, rest) = raw
            .split_once("://")
            .ok_or_else(|| invalid("it must start with https://"))?;
        let tls = match scheme.to_ascii_lowercase().as_str() {
            "https" => true,
            "http" => false,
            _ => return Err(invalid("it must start with https://")),
        };
        if rest.contains(['?', '#']) {
            return Err(invalid("it must not have a query or fragment"));
        }
        let (authority, path) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
        if authority.contains('@') {
            return Err(invalid("it must not contain credentials"));
        }
        let authority = authority.to_ascii_lowercase();
        let (host, port) = if let Some(after) = authority.strip_prefix('[') {
            let (ip, after) = after
                .split_once(']')
                .ok_or_else(|| invalid("malformed IPv6 address"))?;
            let ip: std::net::Ipv6Addr =
                ip.parse().map_err(|_| invalid("malformed IPv6 address"))?;
            let port = match after {
                "" => None,
                _ => Some(
                    after
                        .strip_prefix(':')
                        .ok_or_else(|| invalid("malformed port"))?,
                ),
            };
            (ip.to_string(), port)
        } else {
            let (host, port) = match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority.as_str(), None),
            };
            let valid = !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'));
            if !valid {
                return Err(invalid("malformed host name"));
            }
            (host.to_owned(), port)
        };
        let port = match port {
            None => {
                if tls {
                    443
                } else {
                    80
                }
            }
            Some(port) => Some(port)
                .filter(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|port| port.parse::<u16>().ok())
                .filter(|&port| port != 0)
                .ok_or_else(|| invalid("malformed port"))?,
        };
        if !tls && !is_loopback(&host) {
            return Err(invalid(
                "it must use https:// (http:// only for this computer)",
            ));
        }
        let path = path.trim_end_matches('/');
        let path_ok = path.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'/' | b'-'
                        | b'.'
                        | b'_'
                        | b'~'
                        | b'%'
                        | b'!'
                        | b'$'
                        | b'&'
                        | b'\''
                        | b'('
                        | b')'
                        | b'*'
                        | b'+'
                        | b','
                        | b';'
                        | b'='
                        | b':'
                        | b'@'
                )
        });
        if !path_ok {
            return Err(invalid("malformed path"));
        }
        Ok(Self {
            tls,
            host,
            port,
            path: path.to_owned(),
        })
    }

    fn default_port(&self) -> u16 {
        if self.tls { 443 } else { 80 }
    }

    /// `host[:port]` with IPv6 brackets, the port only when not default.
    fn authority(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == self.default_port() {
            host
        } else {
            format!("{host}:{}", self.port)
        }
    }

    /// The normalized base URL.
    fn base(&self) -> String {
        let scheme = if self.tls { "https" } else { "http" };
        format!("{scheme}://{}{}", self.authority(), self.path)
    }

    /// The agent's WebSocket endpoint.
    fn agent_endpoint(&self) -> String {
        let scheme = if self.tls { "wss" } else { "ws" };
        format!("{scheme}://{}{}/v1/agent", self.authority(), self.path)
    }
}

fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// Normalizes a relay base URL: `https://host[:port][/path]` (`http://`
/// only for loopback hosts), lowercase scheme and host, no default port,
/// no trailing slash.
///
/// Errors: `bad_request`.
pub(crate) fn normalize_url(raw: &str) -> Result<String, AgentError> {
    RelayUrl::parse(raw).map(|url| url.base())
}

/// The current time in Unix milliseconds.
fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

/// Whether a client timestamp (Unix milliseconds) is within the allowed
/// clock skew.
fn fresh(ts: f64) -> bool {
    let skew = MAX_CLOCK_SKEW.as_millis() as f64;
    ts.is_finite() && (ts - now_millis() as f64).abs() <= skew
}

/// Relay connection state and the replay window.
#[derive(Default)]
pub(crate) struct Relay {
    state: Mutex<State>,
    /// Per device: request ids seen within [`REPLAY_WINDOW`].
    seen: Mutex<HashMap<String, HashMap<String, Instant>>>,
}

#[derive(Default)]
struct State {
    status: RelayStatus,
    task: Option<JoinHandle<()>>,
    /// Incremented on every start and stop; reports of an older connection
    /// task are ignored.
    generation: u64,
}

impl Relay {
    /// Records request `id` of `device`.
    ///
    /// Errors: `request_expired` when it was seen within the window,
    /// `rate_limited` when the device sent too many requests in it.
    fn remember(&self, device: &str, id: &str) -> Result<(), AgentError> {
        let now = Instant::now();
        let mut seen = lock(&self.seen);
        let ids = seen.entry(device.to_owned()).or_default();
        ids.retain(|_, at| now.duration_since(*at) < REPLAY_WINDOW);
        if ids.contains_key(id) {
            return Err(AgentError::new(
                ErrorCode::RequestExpired,
                "this request was already received",
            ));
        }
        if ids.len() >= MAX_SEEN_PER_DEVICE {
            return Err(AgentError::new(
                ErrorCode::RateLimited,
                "too many requests from this device; try again later",
            ));
        }
        ids.insert(id.to_owned(), now);
        Ok(())
    }

    /// Drops the replay state of a revoked device.
    pub(crate) fn forget_device(&self, device: &str) {
        lock(&self.seen).remove(device);
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.state).task.take() {
            task.abort();
        }
    }
}

impl Inner {
    pub(crate) fn relay_info(&self) -> RelayInfo {
        let status = lock(&self.relay.state).status.clone();
        self.relay_info_with(status)
    }

    fn relay_info_with(&self, status: RelayStatus) -> RelayInfo {
        let config = lock(&self.config);
        RelayInfo {
            url: config.relay.url.clone(),
            enabled: config.relay.enabled,
            status,
        }
    }

    /// Stores the relay settings and starts, restarts or stops the
    /// connection accordingly. The first URL creates the relay secret.
    ///
    /// Errors: `bad_request` (URL), `internal` (configuration file).
    pub(crate) fn set_relay(
        self: &Arc<Self>,
        url: Option<String>,
        enabled: bool,
    ) -> Result<RelayInfo, AgentError> {
        let url = url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(normalize_url)
            .transpose()?;
        let changed = self.update_config(|config| {
            let before = config.relay.clone();
            if config.relay.secret.is_none() && url.is_some() {
                config.relay.secret = Some(crypto::b64u(&crate::ids::random_bytes::<32>()?));
            }
            config.relay.url = url;
            config.relay.enabled = enabled;
            Ok(config.relay != before)
        })?;
        if changed {
            let info = self.relay_info();
            tracing::info!(url = ?info.url, enabled = info.enabled, "relay settings changed");
            self.restart_relay();
        } else if !matches!(
            lock(&self.relay.state).status,
            RelayStatus::Connecting | RelayStatus::Connected { .. }
        ) {
            // Retry right away when it is off or waiting after a failure.
            self.restart_relay();
        }
        Ok(self.relay_info())
    }

    /// Stops the connection task, if any, and starts a new one when the
    /// relay is enabled with a URL. Outstanding relay pairings are dropped.
    pub(crate) fn restart_relay(self: &Arc<Self>) {
        let (target, secret) = {
            let config = lock(&self.config);
            let relay = &config.relay;
            let target = relay
                .url
                .as_deref()
                .filter(|_| relay.enabled)
                .and_then(|url| RelayUrl::parse(url).ok());
            (target, relay.secret_bytes())
        };
        self.clear_relay_pairings();
        let mut state = lock(&self.relay.state);
        state.generation += 1;
        if let Some(task) = state.task.take() {
            task.abort();
            tracing::info!("relay connection stopped");
        }
        let status = match (target, secret) {
            (Some(target), Some(secret)) => {
                let generation = state.generation;
                state.task = Some(self.runtime.spawn(connection::run(
                    Arc::downgrade(self),
                    generation,
                    target,
                    secret,
                )));
                RelayStatus::Connecting
            }
            _ => RelayStatus::Off,
        };
        // Always announced: the URL or the switch may have changed.
        state.status = status.clone();
        self.emit(Event::Relay {
            relay: self.relay_info_with(status),
        });
    }

    /// Records a status of the connection task started as `generation` and
    /// announces it when it changed.
    fn set_relay_status(&self, generation: u64, status: RelayStatus) {
        let mut state = lock(&self.relay.state);
        if state.generation != generation || state.status == status {
            return;
        }
        state.status = status.clone();
        // Sent under the lock so concurrent reports cannot reorder.
        self.emit(Event::Relay {
            relay: self.relay_info_with(status),
        });
    }

    /// A one-time pairing link for a phone or backend, valid 10 minutes.
    ///
    /// Errors: `relay_not_configured` unless connected to the relay.
    pub(crate) fn create_relay_pairing(&self) -> Result<RelayPairing, AgentError> {
        let RelayStatus::Connected { agent_id } = lock(&self.relay.state).status.clone() else {
            return Err(AgentError::new(
                ErrorCode::RelayNotConfigured,
                "the agent is not connected to a relay",
            ));
        };
        let Some(base) = lock(&self.config).relay.url.clone() else {
            return Err(AgentError::new(
                ErrorCode::RelayNotConfigured,
                "no relay URL is set",
            ));
        };
        let (code, key, expires_at) = self.issue_relay_pairing()?;
        let link = format!(
            "{base}/m/#relay={agent_id}&code={code}&key={}",
            crypto::b64u(&key)
        );
        Ok(RelayPairing {
            qr_svg: crate::access::qr_svg(&link)?,
            link,
            expires_at,
        })
    }
}

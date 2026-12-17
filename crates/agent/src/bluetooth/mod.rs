//! Bluetooth Low Energy access: the agent advertises a GATT service, and
//! phones or apps send the same API requests as over HTTP. Requests are
//! dispatched into the HTTP router, so authorization, validation and the job
//! queue are shared with every other channel.
//!
//! The wire protocol is documented for app developers in
//! `docs/bluetooth.md`; the JS SDK (`sdk/js`) implements the client side.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;

use crate::error::{AgentError, ErrorCode};

#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    allow(dead_code)
)]
mod dispatch;
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    allow(dead_code)
)]
mod frame;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    allow(dead_code)
)]
mod session;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
use self::windows as platform;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;

/// Primary GATT service of the agent.
pub const SERVICE_UUID: &str = "6f6e656f-7378-4000-8000-7072696e7400";
/// Client → agent: write (with or without response), encryption required.
pub const REQUEST_UUID: &str = "6f6e656f-7378-4001-8000-7072696e7400";
/// Agent → client: notify.
pub const RESPONSE_UUID: &str = "6f6e656f-7378-4002-8000-7072696e7400";
/// Read: `{"name","version","api"}` as UTF-8 JSON (same as `/health`).
pub const INFO_UUID: &str = "6f6e656f-7378-4003-8000-7072696e7400";

/// Mirrored by `BluetoothStatus` in `ui/src/api.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum BluetoothStatus {
    Off,
    Starting,
    /// Advertising under `name`; `clients` connected centrals.
    Advertising {
        name: String,
        clients: u32,
    },
    Unavailable {
        error: AgentError,
    },
}

/// Who answers Bluetooth pairing requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BluetoothPairing {
    /// The system's pairing agent (desktop environments provide one).
    System,
    /// The agent itself: it accepts Just Works pairing from devices
    /// connected while it advertises, for headless servers that run no
    /// pairing agent. Linux only; macOS and Windows always use the system.
    JustWorks,
}

/// Runs while alive; stops advertising and disconnects clients on drop.
pub struct BluetoothService {
    _peripheral: Peripheral,
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
type Peripheral = platform::Peripheral;

/// No peripheral exists where Bluetooth access is unsupported.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
enum Peripheral {}

/// Starts advertising `name` and serving requests through `router`.
/// `on_status` is called on every status change, from any thread, possibly
/// before this returns.
///
/// Blocks until the platform accepted the service (on macOS this includes
/// the user answering the Bluetooth permission prompt, at most 30 s; on
/// Linux BlueZ registering the service and the advertisement, at most
/// 15 s); call it from a blocking context. Windows cannot advertise a
/// custom name, so clients see the computer's Bluetooth name there, which
/// the `Advertising` status reports. Linux serves one device at a time
/// because BlueZ notifies every subscribed device.
///
/// Errors: `bluetooth_unavailable`.
pub fn start(
    router: axum::Router,
    runtime: tokio::runtime::Handle,
    name: &str,
    pairing: BluetoothPairing,
    on_status: Arc<dyn Fn(BluetoothStatus) + Send + Sync>,
) -> Result<BluetoothService, AgentError> {
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    {
        // The Linux peripheral runs its D-Bus connection on the runtime.
        #[cfg(target_os = "linux")]
        let spawner = runtime.clone();
        let hub = session::Hub::new(runtime, dispatch::Dispatcher::new(router));
        on_status(BluetoothStatus::Starting);
        #[cfg(target_os = "linux")]
        let peripheral = platform::Peripheral::start(hub, &spawner, name, pairing, on_status)?;
        #[cfg(not(target_os = "linux"))]
        let peripheral = {
            let _ = pairing;
            platform::Peripheral::start(hub, name, on_status)?
        };
        Ok(BluetoothService {
            _peripheral: peripheral,
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = (router, runtime, name, pairing, on_status);
        Err(unavailable(
            "Bluetooth access is not supported on this system",
        ))
    }
}

fn unavailable(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::BluetoothUnavailable, message)
}

/// The value of the `INFO_UUID` characteristic.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    allow(dead_code)
)]
fn info() -> Vec<u8> {
    serde_json::to_vec(&crate::http::Health {
        name: crate::SERVICE_NAME,
        version: crate::VERSION,
        api: "v1",
    })
    .unwrap_or_default()
}

/// State shared by a running peripheral and its platform callbacks.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    allow(dead_code)
)]
struct Context {
    hub: session::Hub,
    /// The name clients see.
    name: String,
    on_status: Arc<dyn Fn(BluetoothStatus) + Send + Sync>,
    /// Set when the service is dropped; silences late platform events.
    stopped: AtomicBool,
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    allow(dead_code)
)]
impl Context {
    fn new(
        hub: session::Hub,
        name: String,
        on_status: Arc<dyn Fn(BluetoothStatus) + Send + Sync>,
    ) -> Self {
        Self {
            hub,
            name,
            on_status,
            stopped: AtomicBool::new(false),
        }
    }

    fn report(&self, status: BluetoothStatus) {
        if !self.stopped.load(Ordering::Acquire) {
            (self.on_status)(status);
        }
    }

    fn report_advertising(&self) {
        self.report(BluetoothStatus::Advertising {
            name: self.name.clone(),
            clients: u32::try_from(self.hub.clients()).unwrap_or(u32::MAX),
        });
    }

    /// A runtime failure: clients are gone until the platform recovers.
    fn report_unavailable(&self, message: impl Into<String>) {
        self.hub.clear();
        self.report(BluetoothStatus::Unavailable {
            error: unavailable(message),
        });
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Silences further status reports and ends every session.
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.hub.clear();
    }
}

/// A UUID string as a 128-bit integer (big-endian reading of its hex
/// digits), evaluated at compile time.
#[cfg(any(windows, test))]
const fn uuid_u128(uuid: &str) -> u128 {
    let bytes = uuid.as_bytes();
    let mut value: u128 = 0;
    let mut digits = 0;
    let mut i = 0;
    while i < bytes.len() {
        let digit = match bytes[i] {
            b'0'..=b'9' => bytes[i] - b'0',
            b'a'..=b'f' => bytes[i] - b'a' + 10,
            b'A'..=b'F' => bytes[i] - b'A' + 10,
            b'-' => {
                i += 1;
                continue;
            }
            _ => panic!("invalid UUID character"),
        };
        value = (value << 4) | digit as u128;
        digits += 1;
        i += 1;
    }
    assert!(digits == 32, "a UUID has 32 hex digits");
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuids_parse_to_their_hex_value() {
        assert_eq!(
            uuid_u128(SERVICE_UUID),
            0x6f6e656f_7378_4000_8000_7072696e7400
        );
        assert_eq!(
            uuid_u128(RESPONSE_UUID),
            0x6f6e656f_7378_4002_8000_7072696e7400
        );
    }

    #[test]
    fn info_matches_health() {
        let info: serde_json::Value = serde_json::from_slice(&info()).unwrap();
        assert_eq!(
            info,
            serde_json::json!({
                "name": "oneosx-print-agent",
                "version": crate::VERSION,
                "api": "v1",
            })
        );
    }

    #[test]
    fn status_serializes_with_state_tag() {
        let status = BluetoothStatus::Advertising {
            name: "oneosx-ab12".into(),
            clients: 2,
        };
        assert_eq!(
            serde_json::to_value(status).unwrap(),
            serde_json::json!({ "state": "advertising", "name": "oneosx-ab12", "clients": 2 })
        );
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    #[tokio::test]
    async fn unsupported_platforms_report_unavailable() {
        let result = start(
            axum::Router::new(),
            tokio::runtime::Handle::current(),
            "oneosx-0000",
            BluetoothPairing::System,
            Arc::new(|_| {}),
        );
        // `BluetoothService` is uninhabited here, so `Err` is the only case.
        let Err(error) = result;
        assert_eq!(error.code, ErrorCode::BluetoothUnavailable);
    }
}

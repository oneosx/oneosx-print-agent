//! Bluetooth Low Energy access: the agent advertises a GATT service, and
//! phones or apps send the same API requests as over HTTP. Requests are
//! dispatched into the HTTP router, so authorization, validation and the job
//! queue are shared with every other channel.

use std::sync::Arc;

use serde::Serialize;

use crate::error::AgentError;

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

/// Runs while alive; stops advertising and disconnects clients on drop.
pub struct BluetoothService {
    _private: (),
}

/// Starts advertising `name` and serving requests through `router`.
/// `on_status` is called on every status change, from any thread.
/// Errors: `bluetooth_unavailable`.
pub fn start(
    router: axum::Router,
    runtime: tokio::runtime::Handle,
    name: &str,
    on_status: Arc<dyn Fn(BluetoothStatus) + Send + Sync>,
) -> Result<BluetoothService, AgentError> {
    let _ = (router, runtime, name, on_status);
    todo!("implemented by the Bluetooth slice")
}

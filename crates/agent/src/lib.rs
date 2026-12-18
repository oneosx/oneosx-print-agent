//! Core of the print agent. Has no GUI dependency so it can be built and
//! tested on its own; the desktop shell in `src-tauri` embeds it.
//!
//! [`Agent::start`] loads the configuration, starts the per-printer job
//! queues, printer status polling and the HTTP API; the shell drives
//! everything else through the [`Agent`] methods and [`Event`]s. The
//! headless server (`crates/server`) embeds it the same way; [`admin`] holds
//! the commands both expose.

mod access;
pub mod admin;
mod agent;
pub mod bluetooth;
mod bluetooth_printer;
mod calibration_page;
mod clock;
mod config;
mod design;
mod discovery;
mod document;
pub mod encode;
pub mod error;
mod events;
mod http;
mod ids;
pub mod ipp;
mod job;
pub mod logging;
pub mod model;
mod net;
mod pdf_post;
mod peer;
mod preview;
mod printers;
mod queue;
pub mod raster;
mod raw_port;
mod relay;
pub mod render;
mod server;
mod share;
pub mod system;
pub mod template;
#[cfg(test)]
mod testing;
mod tunnel;
mod update;

pub use access::{ApprovedOrigin, Device, OriginRequest, Pairing};
pub use agent::{
    Agent, AgentOptions, ServerMode, ServiceStatus, Settings, SettingsUpdate, StaticAssets,
    launcher_path, resolve_data_dir,
};
pub use bluetooth::BluetoothStatus;
pub use design::{DesignInput, DesignRequest};
pub use discovery::DiscoveredPrinter;
pub use events::Event;
pub use job::{
    ContentType, JobContent, JobRecord, JobRequest, JobState, OutputInfo, OutputKind, Source,
};
pub use peer::{PeerConnection, PeerPrinter};
pub use preview::{Preview, PreviewPage};
pub use printers::{
    BluetoothGattCharacteristic, BluetoothGattService, BluetoothPrinter, HiddenPrinter,
    NetworkProtocol, NewBluetoothPrinter, NewNetworkPrinter, Printer, PrinterKind, PrinterUpdate,
};
pub use raw_port::{NewRawPort, RawPort, RawPortState};
pub use relay::{RelayInfo, RelayPairing, RelayStatus};
pub use server::DEFAULT_PORTS;
pub use update::UpdateStatus;

/// Identifies this service in `/api/v1/health`; the JS SDK uses it to tell the
/// agent apart from other services that happen to own a candidate port.
pub const SERVICE_NAME: &str = "oneosx-print-agent";

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

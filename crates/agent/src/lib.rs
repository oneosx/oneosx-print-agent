//! Core of the print agent. Has no GUI dependency so it can be built and
//! tested on its own; the desktop shell in `src-tauri` embeds it.

pub mod http;
mod server;

pub use server::{BindError, DEFAULT_PORTS, bind, serve};

/// Identifies this service in `/api/v1/health`; the JS SDK uses it to tell the
/// agent apart from other services that happen to own a candidate port.
pub const SERVICE_NAME: &str = "oneosx-print-agent";

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

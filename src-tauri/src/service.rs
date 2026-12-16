//! Starts the embedded HTTP service and reports its state to the UI.

use std::net::{IpAddr, Ipv4Addr};

use oneosx_print_agent::{DEFAULT_PORTS, bind, serve};
use serde::Serialize;

/// Mirrored by `ServiceStatus` in `ui/src/api.ts`.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ServiceStatus {
    Running { port: u16 },
    Failed { code: &'static str, message: String },
}

/// Binds synchronously so the outcome is known before the window opens, then
/// serves in the background.
pub fn start() -> ServiceStatus {
    // LAN access arrives with device pairing; until then only local pages can
    // reach the agent.
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    match tauri::async_runtime::block_on(bind(ip, DEFAULT_PORTS)) {
        Ok(listener) => {
            let port = match listener.local_addr() {
                Ok(addr) => addr.port(),
                Err(err) => {
                    return ServiceStatus::Failed {
                        code: "listen_failed",
                        message: err.to_string(),
                    };
                }
            };
            tracing::info!(%ip, port, "HTTP service listening");
            tauri::async_runtime::spawn(async move {
                if let Err(err) = serve(listener).await {
                    tracing::error!(error = %err, "HTTP service stopped");
                }
            });
            ServiceStatus::Running { port }
        }
        Err(err) => {
            tracing::error!(error = %err, "HTTP service failed to start");
            ServiceStatus::Failed {
                code: err.code(),
                message: err.to_string(),
            }
        }
    }
}

#[tauri::command]
pub fn service_status(status: tauri::State<'_, ServiceStatus>) -> ServiceStatus {
    status.inner().clone()
}

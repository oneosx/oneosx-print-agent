//! Build script: generates the app permission manifest for the IPC commands,
//! so they can be restricted to the `main` window (see
//! `capabilities/default.json`). The hidden HTML render window has no IPC
//! permissions.

/// Every command registered in `main.rs`'s `generate_handler!`.
const COMMANDS: &[&str] = &[
    "get_overview",
    "list_printers",
    "get_capabilities",
    "add_network_printer",
    "update_printer",
    "remove_printer",
    "set_default_printer",
    "test_print",
    "list_jobs",
    "cancel_job",
    "list_origins",
    "revoke_origin",
    "list_origin_requests",
    "answer_origin_request",
    "list_devices",
    "create_pairing",
    "revoke_device",
    "get_settings",
    "update_settings",
    "get_logs",
];

fn main() {
    let attributes = tauri_build::Attributes::new()
        .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS));
    if let Err(error) = tauri_build::try_build(attributes) {
        panic!("tauri-build failed: {error}");
    }
}

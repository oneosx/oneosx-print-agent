//! Build script: generates the app permission manifest for the IPC commands,
//! so they can be restricted to the `main` window (see
//! `capabilities/default.json`). The hidden HTML render window has no IPC
//! permissions.
//!
//! On macOS it also embeds `Info.plist` into release executables, so a bare
//! executable (outside the `.app` bundle) has the Bluetooth usage text that
//! macOS requires before it lets the process use Bluetooth.

/// Every command registered in `main.rs`'s `generate_handler!`.
const COMMANDS: &[&str] = &[
    "get_overview",
    "check_updates",
    "list_printers",
    "get_capabilities",
    "add_network_printer",
    "discover_printers",
    "update_printer",
    "remove_printer",
    "list_hidden_printers",
    "restore_printer",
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
    "submit_job",
    "preview_job",
    "job_thumbnail",
    "job_output",
    "save_job_output",
    "save_text_file",
    "render_barcode",
    "print_calibration_page",
    "get_design_request",
    "finish_design",
    "connect_peer",
    "peer_printers",
    "add_peer_printers",
    "get_relay",
    "set_relay",
    "create_relay_pairing",
    "set_printer_shared",
    "list_raw_ports",
    "add_raw_port",
    "remove_raw_port",
];

/// Merged into the bundle's `Contents/Info.plist` by the Tauri bundler and,
/// in development builds, embedded into the executable by
/// `tauri::generate_context!`.
const INFO_PLIST: &str = "Info.plist";

fn main() {
    let attributes = tauri_build::Attributes::new()
        .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS));
    if let Err(error) = tauri_build::try_build(attributes) {
        panic!("tauri-build failed: {error}");
    }
    embed_info_plist();
}

/// Development builds already carry `Info.plist` in the `__info_plist`
/// section (`generate_context!` embeds it); release builds (`custom-protocol`)
/// do not, so the linker adds the section here. Doing both would create the
/// section twice.
fn embed_info_plist() {
    println!("cargo:rerun-if-changed={INFO_PLIST}");
    let macos = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos");
    if !macos || tauri_build::is_dev() {
        return;
    }
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .unwrap_or_else(|error| panic!("CARGO_MANIFEST_DIR is not set: {error}"));
    let plist = std::path::Path::new(&manifest_dir).join(INFO_PLIST);
    let plist = plist.display().to_string();
    // `-Wl,` splits its argument at commas.
    assert!(
        !plist.contains(','),
        "cannot embed {plist}: the path contains a comma"
    );
    println!("cargo:rustc-link-arg-bins=-Wl,-sectcreate,__TEXT,__info_plist,{plist}");
}

//! IPC commands of the desktop window: thin wrappers around the agent and
//! `oneosx_print_agent::admin`, which the headless server's admin API calls
//! too. Shapes are mirrored in `ui/src/api.ts`. Rejections serialize as
//! `{code, message}` (`AgentError`).

use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use oneosx_print_agent::admin::{self, Overview};
use oneosx_print_agent::error::{AgentError, ErrorCode};
use oneosx_print_agent::logging::{LogLine, LogTail};
use oneosx_print_agent::model::{Capabilities, UiLanguage, deserialize_nullable};
use oneosx_print_agent::template::{BarcodeRequest, PrintTemplate};
use oneosx_print_agent::{
    Agent, ApprovedOrigin, BluetoothGattService, BluetoothPrinter, DesignRequest, Device,
    DiscoveredPrinter, HiddenPrinter, JobRecord, JobRequest, NewBluetoothPrinter,
    NewNetworkPrinter, NewRawPort, OriginRequest, Pairing, PeerConnection, Printer, PrinterUpdate,
    RawPort, RelayInfo, RelayPairing, Settings, SettingsUpdate, Source, UpdateStatus,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager as _, State};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_dialog::DialogExt as _;

use crate::i18n::{Lang, Text};

type Result<T, E = AgentError> = std::result::Result<T, E>;

#[tauri::command]
pub fn get_overview(agent: State<'_, Agent>) -> Overview {
    admin::overview(&agent)
}

/// Checks for a newer version now; never fails (a failure is a status).
#[tauri::command]
pub async fn check_updates(agent: State<'_, Agent>) -> Result<UpdateStatus> {
    Ok(agent.check_updates().await)
}

#[tauri::command]
pub fn list_printers(agent: State<'_, Agent>) -> Vec<Printer> {
    agent.printers()
}

#[tauri::command]
pub async fn get_capabilities(agent: State<'_, Agent>, id: String) -> Result<Capabilities> {
    admin::capabilities(&agent, id).await
}

#[tauri::command]
pub async fn add_network_printer(
    agent: State<'_, Agent>,
    printer: NewNetworkPrinter,
) -> Result<Printer> {
    admin::add_network_printer(&agent, printer).await
}

#[tauri::command]
pub async fn update_printer(
    agent: State<'_, Agent>,
    id: String,
    update: PrinterUpdate,
) -> Result<Printer> {
    admin::update_printer(&agent, id, update).await
}

#[tauri::command]
pub async fn discover_printers(
    agent: State<'_, Agent>,
    seconds: Option<u64>,
) -> Result<Vec<DiscoveredPrinter>> {
    admin::discover_printers(&agent, seconds).await
}

#[tauri::command]
pub async fn discover_bluetooth_printers(
    agent: State<'_, Agent>,
    seconds: Option<u64>,
) -> Result<Vec<BluetoothPrinter>> {
    admin::discover_bluetooth_printers(&agent, seconds).await
}

#[tauri::command]
pub async fn bluetooth_gatt(
    agent: State<'_, Agent>,
    device_id: String,
) -> Result<Vec<BluetoothGattService>> {
    admin::bluetooth_gatt(&agent, device_id).await
}

#[tauri::command]
pub async fn add_bluetooth_printer(
    agent: State<'_, Agent>,
    printer: NewBluetoothPrinter,
) -> Result<Printer> {
    admin::add_bluetooth_printer(&agent, printer).await
}

/// Deletes a network printer or hides a system printer.
#[tauri::command]
pub fn remove_printer(agent: State<'_, Agent>, id: String) -> Result<()> {
    agent.remove_printer(&id)
}

#[tauri::command]
pub fn list_hidden_printers(agent: State<'_, Agent>) -> Vec<HiddenPrinter> {
    agent.hidden_printers()
}

#[tauri::command]
pub fn restore_printer(agent: State<'_, Agent>, id: String) -> Result<()> {
    agent.restore_printer(&id)
}

#[tauri::command]
pub fn set_default_printer(agent: State<'_, Agent>, id: Option<String>) -> Result<()> {
    agent.set_default_printer(id.as_deref())
}

/// The test label is titled in the UI language.
#[tauri::command]
pub fn test_print(agent: State<'_, Agent>, id: String) -> Result<JobRecord> {
    let lang = Lang::detect(agent.settings().language);
    admin::test_print(&agent, &id, lang.text(Text::TestLabelTitle))
}

#[tauri::command]
pub fn list_jobs(agent: State<'_, Agent>) -> Vec<JobRecord> {
    agent.jobs()
}

/// Queues a job from this window (source `local`).
#[tauri::command]
pub async fn submit_job(agent: State<'_, Agent>, request: JobRequest) -> Result<JobRecord> {
    let agent = agent.inner().clone();
    // Validating content (template images, PDFs) is CPU work.
    blocking(move || agent.submit(request, Source::Local)).await
}

#[tauri::command]
pub async fn preview_job(
    agent: State<'_, Agent>,
    request: JobRequest,
    max_pages: Option<u8>,
) -> Result<oneosx_print_agent::Preview> {
    agent.preview(request, Source::Local, max_pages).await
}

/// Page 1 of the job as a `data:image/png;base64,…` URL.
#[tauri::command]
pub fn job_thumbnail(agent: State<'_, Agent>, id: String) -> Result<String> {
    let png = agent.job_thumbnail(&id, None)?;
    Ok(format!("data:image/png;base64,{}", STANDARD.encode(png)))
}

#[tauri::command]
pub fn job_output(agent: State<'_, Agent>, id: String) -> Result<admin::JobOutputView> {
    admin::job_output_view(&agent, &id)
}

/// Saves what was sent to the printer where the user picks, `<id>.<ext>`
/// by default. `false` when the dialog was canceled.
#[tauri::command]
pub async fn save_job_output(app: AppHandle, agent: State<'_, Agent>, id: String) -> Result<bool> {
    let (info, bytes) = agent.job_output(&id, None)?;
    let name = format!("{id}.{}", info.kind.extension(&bytes));
    let Some(path) = ask_save_path(&app, &name).await? else {
        return Ok(false);
    };
    write_file(path, bytes).await?;
    Ok(true)
}

/// Saves `contents` (UTF-8) where the user picks, `name` by default.
/// `false` when the dialog was canceled.
#[tauri::command]
pub async fn save_text_file(app: AppHandle, name: String, contents: String) -> Result<bool> {
    // A suggested name only, never a path.
    let name = Path::new(&name)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let Some(path) = ask_save_path(&app, &name).await? else {
        return Ok(false);
    };
    write_file(path, contents.into_bytes()).await?;
    Ok(true)
}

/// Asks where to save a file, in a native dialog attached to the main
/// window. `None` when the user cancels.
async fn ask_save_path(app: &AppHandle, name: &str) -> Result<Option<PathBuf>> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file().set_file_name(name);
    if let Some(window) = app.get_webview_window(crate::MAIN_WINDOW) {
        dialog = dialog.set_parent(&window);
    }
    dialog.save_file(move |path| {
        let _ = sender.send(path);
    });
    let picked = receiver
        .await
        .map_err(|_| AgentError::new(ErrorCode::Internal, "the save dialog could not be shown"))?;
    picked
        .map(|path| {
            path.into_path().map_err(|err| {
                AgentError::new(ErrorCode::Internal, format!("unusable file path: {err}"))
            })
        })
        .transpose()
}

async fn write_file(path: PathBuf, contents: impl AsRef<[u8]> + Send + 'static) -> Result<()> {
    blocking(move || {
        std::fs::write(&path, contents).map_err(|err| {
            AgentError::new(
                ErrorCode::Internal,
                format!("cannot write {}: {err}", path.display()),
            )
        })?;
        tracing::info!(path = %path.display(), "file saved");
        Ok(())
    })
    .await
}

async fn blocking<T: Send + 'static>(
    call: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tauri::async_runtime::spawn_blocking(call)
        .await
        .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?
}

/// One barcode as a standalone SVG, exactly as templates print it.
#[tauri::command]
pub fn render_barcode(agent: State<'_, Agent>, barcode: BarcodeRequest) -> Result<String> {
    agent.render_barcode(&barcode)
}

#[tauri::command]
pub async fn print_calibration_page(agent: State<'_, Agent>, id: String) -> Result<JobRecord> {
    admin::print_calibration_page(&agent, id).await
}

/// The design request the designer should show, if a page opened one.
#[tauri::command]
pub fn get_design_request(agent: State<'_, Agent>) -> Option<DesignRequest> {
    agent.design_request()
}

/// Answers the design request: the saved template, or `None` to cancel. An
/// invalid template is refused and the request stays open.
#[tauri::command]
pub async fn finish_design(
    agent: State<'_, Agent>,
    id: String,
    template: Option<PrintTemplate>,
) -> Result<()> {
    let agent = agent.inner().clone();
    blocking(move || agent.finish_design(&id, template)).await
}

#[tauri::command]
pub fn cancel_job(agent: State<'_, Agent>, id: String) -> Result<JobRecord> {
    agent.cancel_job(&id)
}

#[tauri::command]
pub fn list_origins(agent: State<'_, Agent>) -> Vec<ApprovedOrigin> {
    agent.origins()
}

#[tauri::command]
pub fn revoke_origin(agent: State<'_, Agent>, origin: String) -> Result<()> {
    agent.revoke_origin(&origin)
}

#[tauri::command]
pub fn list_origin_requests(agent: State<'_, Agent>) -> Vec<OriginRequest> {
    agent.origin_requests()
}

#[tauri::command]
pub fn answer_origin_request(agent: State<'_, Agent>, id: String, allow: bool) -> Result<()> {
    agent.answer_origin_request(&id, allow)
}

#[tauri::command]
pub fn list_devices(agent: State<'_, Agent>) -> Vec<Device> {
    agent.devices()
}

/// Requires LAN access or Bluetooth advertising (`lan_disabled` otherwise).
#[tauri::command]
pub fn create_pairing(agent: State<'_, Agent>) -> Result<Pairing> {
    agent.create_pairing()
}

#[tauri::command]
pub fn revoke_device(agent: State<'_, Agent>, id: String) -> Result<()> {
    agent.revoke_device(&id)
}

/// Pairs with another computer's agent from its pairing link.
#[tauri::command]
pub async fn connect_peer(agent: State<'_, Agent>, link: String) -> Result<PeerConnection> {
    agent.connect_peer(link).await
}

#[tauri::command]
pub async fn peer_printers(agent: State<'_, Agent>, peer: String) -> Result<PeerConnection> {
    agent.peer_printers(peer).await
}

#[tauri::command]
pub async fn add_peer_printers(
    agent: State<'_, Agent>,
    peer: String,
    printers: Vec<String>,
) -> Result<Vec<Printer>> {
    agent.add_peer_printers(peer, printers).await
}

#[tauri::command]
pub fn get_relay(agent: State<'_, Agent>) -> RelayInfo {
    agent.relay()
}

#[tauri::command]
pub fn set_relay(agent: State<'_, Agent>, url: Option<String>, enabled: bool) -> Result<RelayInfo> {
    agent.set_relay(url, enabled)
}

/// `relay_not_configured` unless the relay is connected.
#[tauri::command]
pub fn create_relay_pairing(agent: State<'_, Agent>) -> Result<RelayPairing> {
    agent.create_relay_pairing()
}

#[tauri::command]
pub fn set_printer_shared(agent: State<'_, Agent>, id: String, shared: bool) -> Result<Printer> {
    agent.set_printer_shared(&id, shared)
}

#[tauri::command]
pub fn list_raw_ports(agent: State<'_, Agent>) -> Vec<RawPort> {
    agent.raw_ports()
}

#[tauri::command]
pub fn add_raw_port(agent: State<'_, Agent>, port: NewRawPort) -> Result<RawPort> {
    agent.add_raw_port(port)
}

#[tauri::command]
pub fn remove_raw_port(agent: State<'_, Agent>, id: String) -> Result<()> {
    agent.remove_raw_port(&id)
}

/// Agent settings plus the shell-owned autostart flag.
#[derive(Serialize)]
pub struct DesktopSettings {
    #[serde(flatten)]
    settings: Settings,
    autostart: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopSettingsUpdate {
    lan_enabled: Option<bool>,
    bluetooth_enabled: Option<bool>,
    autostart: Option<bool>,
    /// Explicit `null` follows the system again; absent leaves it unchanged.
    #[serde(default, deserialize_with = "deserialize_nullable")]
    language: Option<Option<UiLanguage>>,
    update_check: Option<bool>,
}

fn desktop_settings(app: &AppHandle, agent: &Agent) -> Result<DesktopSettings> {
    Ok(DesktopSettings {
        settings: agent.settings(),
        autostart: autostart_enabled(app)?,
    })
}

fn autostart_enabled(app: &AppHandle) -> Result<bool> {
    app.autolaunch().is_enabled().map_err(|err| {
        AgentError::new(ErrorCode::Internal, format!("cannot read autostart: {err}"))
    })
}

#[tauri::command]
pub fn get_settings(app: AppHandle, agent: State<'_, Agent>) -> Result<DesktopSettings> {
    desktop_settings(&app, &agent)
}

#[tauri::command]
pub async fn update_settings(
    app: AppHandle,
    agent: State<'_, Agent>,
    update: DesktopSettingsUpdate,
) -> Result<DesktopSettings> {
    if let Some(enable) = update.autostart {
        let autolaunch = app.autolaunch();
        let result = if enable {
            autolaunch.enable()
        } else {
            autolaunch.disable()
        };
        result.map_err(|err| {
            AgentError::new(
                ErrorCode::Internal,
                format!("cannot change autostart: {err}"),
            )
        })?;
        tracing::info!(enabled = enable, "autostart changed");
    }
    if update.lan_enabled.is_some()
        || update.bluetooth_enabled.is_some()
        || update.language.is_some()
        || update.update_check.is_some()
    {
        let before = agent.settings().language;
        let settings = agent
            .update_settings(SettingsUpdate {
                lan_enabled: update.lan_enabled,
                bluetooth_enabled: update.bluetooth_enabled,
                language: update.language,
                update_check: update.update_check,
            })
            .await?;
        if settings.language != before {
            apply_language(&app, Lang::detect(settings.language));
        }
    }
    desktop_settings(&app, &agent)
}

/// Native text follows a language change right away; the web UI reloads
/// itself.
fn apply_language(app: &AppHandle, lang: Lang) {
    crate::tray::set_language(app, lang);
    if let Some(window) = app.get_webview_window(crate::MAIN_WINDOW)
        && let Err(err) = window.set_title(lang.text(Text::AppName))
    {
        tracing::warn!(error = %err, "cannot update window title");
    }
}

#[tauri::command]
pub fn get_logs(logs: State<'_, LogTail>) -> Vec<LogLine> {
    logs.snapshot()
}

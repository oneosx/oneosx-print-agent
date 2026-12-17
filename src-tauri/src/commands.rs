//! IPC commands of the desktop window. Shapes are mirrored in `ui/src/api.ts`.
//! Rejections serialize as `{code, message}` (`AgentError`).

use std::time::Duration;

use oneosx_print_agent::error::{AgentError, ErrorCode};
use oneosx_print_agent::model::{
    Barcode, BarcodeKind, Capabilities, CommandLanguage, LabelTemplate, UiLanguage,
    deserialize_nullable,
};
use oneosx_print_agent::{
    Agent, ApprovedOrigin, BluetoothStatus, Device, DiscoveredPrinter, JobContent, JobRecord,
    JobRequest, NewNetworkPrinter, OriginRequest, Pairing, Printer, PrinterUpdate, ServiceStatus,
    SettingsUpdate,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager as _, State};
use tauri_plugin_autostart::ManagerExt as _;

use crate::i18n::{Lang, Text};
use crate::logging::{LogLine, LogTail};

type Result<T, E = AgentError> = std::result::Result<T, E>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    version: &'static str,
    service: ServiceStatus,
    bluetooth: BluetoothStatus,
    data_dir: String,
    portable: bool,
}

#[tauri::command]
pub fn get_overview(agent: State<'_, Agent>) -> Overview {
    Overview {
        version: oneosx_print_agent::VERSION,
        service: agent.service(),
        bluetooth: agent.bluetooth(),
        data_dir: agent.data_dir().display().to_string(),
        portable: agent.portable(),
    }
}

#[tauri::command]
pub fn list_printers(agent: State<'_, Agent>) -> Vec<Printer> {
    agent.printers()
}

/// Document capabilities of a printer (papers, trays, duplex, color, dpi).
#[tauri::command]
pub async fn get_capabilities(agent: State<'_, Agent>, id: String) -> Result<Capabilities> {
    // Unlike the cached printer list, the first query can call the OS
    // spooler: keep it off the IPC/main thread.
    let agent = agent.inner().clone();
    blocking(move || agent.capabilities(&id)).await
}

/// Adding an IPP printer queries it over the network first: keep it off the
/// IPC/main thread.
#[tauri::command]
pub async fn add_network_printer(
    agent: State<'_, Agent>,
    printer: NewNetworkPrinter,
) -> Result<Printer> {
    let agent = agent.inner().clone();
    blocking(move || agent.add_network_printer(printer)).await
}

#[tauri::command]
pub async fn update_printer(
    agent: State<'_, Agent>,
    id: String,
    update: PrinterUpdate,
) -> Result<Printer> {
    let agent = agent.inner().clone();
    blocking(move || agent.update_printer(&id, update)).await
}

/// Default and bounds of the `seconds` argument of `discover_printers`.
const DISCOVERY_DEFAULT_SECONDS: u64 = 4;
const DISCOVERY_SECONDS: std::ops::RangeInclusive<u64> = 1..=15;

/// Browses the LAN (mDNS) for network printers. Nothing is added.
#[tauri::command]
pub async fn discover_printers(
    agent: State<'_, Agent>,
    seconds: Option<u64>,
) -> Result<Vec<DiscoveredPrinter>> {
    let seconds = seconds.unwrap_or(DISCOVERY_DEFAULT_SECONDS);
    if !DISCOVERY_SECONDS.contains(&seconds) {
        return Err(AgentError::new(
            ErrorCode::BadRequest,
            format!("seconds must be within 1..=15, got {seconds}"),
        ));
    }
    let agent = agent.inner().clone();
    agent.discover_printers(Duration::from_secs(seconds)).await
}

/// Runs a blocking agent call on the blocking pool.
async fn blocking<T: Send + 'static>(
    call: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tauri::async_runtime::spawn_blocking(call)
        .await
        .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?
}

#[tauri::command]
pub fn remove_printer(agent: State<'_, Agent>, id: String) -> Result<()> {
    agent.remove_printer(&id)
}

#[tauri::command]
pub fn set_default_printer(agent: State<'_, Agent>, id: Option<String>) -> Result<()> {
    agent.set_default_printer(id.as_deref())
}

/// Printers with a command language get a label that shows the printer is
/// reachable and its profile (language, dpi, encoding) is right: sized to the
/// profile's media when set (within the label template limits), else
/// 60x40 mm. Other printers get the document test page (`agent.test_page`),
/// a one-page A4 PDF.
#[tauri::command]
pub fn test_print(agent: State<'_, Agent>, id: String) -> Result<JobRecord> {
    let lang = Lang::detect(agent.settings().language);
    let printer = agent
        .printers()
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| AgentError::new(ErrorCode::PrinterNotFound, format!("no printer {id:?}")))?;
    let profile = &printer.profile;
    if profile.language == CommandLanguage::None {
        return agent.test_page(&id);
    }
    let (width_mm, height_mm, gap_mm) = match profile.media {
        Some(media) => (
            media.width_mm.min(TEST_LABEL_MAX_WIDTH_MM),
            media.height_mm.map_or(TEST_LABEL_HEIGHT_MM, |height| {
                height.min(TEST_LABEL_MAX_HEIGHT_MM)
            }),
            // Continuous rolls have no gap.
            if media.height_mm.is_some() {
                media.gap_mm
            } else {
                0.0
            },
        ),
        None => (TEST_LABEL_WIDTH_MM, TEST_LABEL_HEIGHT_MM, 3.0),
    };
    let label = LabelTemplate {
        width_mm,
        height_mm,
        gap_mm,
        title: Some(lang.text(Text::TestLabelTitle).to_owned()),
        barcode: Some(Barcode {
            value: "ONEOSX-TEST".to_owned(),
            kind: BarcodeKind::Code128,
        }),
        lines: vec![format!(
            "{} dpi · {}",
            profile.dpi,
            profile.encoding.to_ascii_uppercase()
        )],
    };
    agent.submit(
        JobRequest {
            printer: Some(id),
            content: JobContent::Label { label },
            copies: None,
            idempotency_key: None,
            document_name: Some(lang.text(Text::TestLabelTitle).to_owned()),
            options: None,
        },
        oneosx_print_agent::Source::Local,
    )
}

/// Test label size without media in the profile; also the label height on
/// continuous rolls.
const TEST_LABEL_WIDTH_MM: f32 = 60.0;
const TEST_LABEL_HEIGHT_MM: f32 = 40.0;
/// Upper bounds of `LabelTemplate` (media may be larger).
const TEST_LABEL_MAX_WIDTH_MM: f32 = 200.0;
const TEST_LABEL_MAX_HEIGHT_MM: f32 = 400.0;

#[tauri::command]
pub fn list_jobs(agent: State<'_, Agent>) -> Vec<JobRecord> {
    agent.jobs()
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

/// Agent settings plus the shell-owned autostart flag.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSettings {
    lan_enabled: bool,
    bluetooth_enabled: bool,
    autostart: bool,
    default_printer: Option<String>,
    /// `None` follows the system.
    language: Option<UiLanguage>,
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
}

fn desktop_settings(app: &AppHandle, agent: &Agent) -> Result<DesktopSettings> {
    let settings = agent.settings();
    Ok(DesktopSettings {
        lan_enabled: settings.lan_enabled,
        bluetooth_enabled: settings.bluetooth_enabled,
        autostart: autostart_enabled(app)?,
        default_printer: settings.default_printer,
        language: settings.language,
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
    {
        let before = agent.settings().language;
        let settings = agent
            .update_settings(SettingsUpdate {
                lan_enabled: update.lan_enabled,
                bluetooth_enabled: update.bluetooth_enabled,
                language: update.language,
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

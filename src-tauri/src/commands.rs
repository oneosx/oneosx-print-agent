//! IPC commands of the desktop window. Shapes are mirrored in `ui/src/api.ts`.
//! Rejections serialize as `{code, message}` (`AgentError`).

use oneosx_print_agent::error::{AgentError, ErrorCode};
use oneosx_print_agent::model::{
    Barcode, BarcodeKind, Capabilities, CommandLanguage, LabelTemplate,
};
use oneosx_print_agent::{
    Agent, ApprovedOrigin, Device, JobContent, JobRecord, JobRequest, NewNetworkPrinter,
    OriginRequest, Pairing, Printer, PrinterUpdate, ServiceStatus, SettingsUpdate,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};
use tauri_plugin_autostart::ManagerExt as _;

use crate::i18n::{Lang, Text};
use crate::logging::{LogLine, LogTail};

type Result<T, E = AgentError> = std::result::Result<T, E>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    version: &'static str,
    service: ServiceStatus,
    data_dir: String,
    portable: bool,
}

#[tauri::command]
pub fn get_overview(agent: State<'_, Agent>) -> Overview {
    Overview {
        version: oneosx_print_agent::VERSION,
        service: agent.service(),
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
    tauri::async_runtime::spawn_blocking(move || agent.capabilities(&id))
        .await
        .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?
}

#[tauri::command]
pub fn add_network_printer(agent: State<'_, Agent>, printer: NewNetworkPrinter) -> Result<Printer> {
    agent.add_network_printer(printer)
}

#[tauri::command]
pub fn update_printer(
    agent: State<'_, Agent>,
    id: String,
    update: PrinterUpdate,
) -> Result<Printer> {
    agent.update_printer(&id, update)
}

#[tauri::command]
pub fn remove_printer(agent: State<'_, Agent>, id: String) -> Result<()> {
    agent.remove_printer(&id)
}

#[tauri::command]
pub fn set_default_printer(agent: State<'_, Agent>, id: Option<String>) -> Result<()> {
    agent.set_default_printer(id.as_deref())
}

/// TSPL printers get a 60x40 mm label that shows the printer is reachable and
/// its profile (language, dpi, encoding) is right. Other printers get the
/// document test page (`agent.test_page`), a one-page A4 PDF.
#[tauri::command]
pub fn test_print(agent: State<'_, Agent>, lang: State<'_, Lang>, id: String) -> Result<JobRecord> {
    let printer = agent
        .printers()
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| AgentError::new(ErrorCode::PrinterNotFound, format!("no printer {id:?}")))?;
    let profile = &printer.profile;
    if profile.language != CommandLanguage::Tspl {
        return agent.test_page(&id);
    }
    let label = LabelTemplate {
        width_mm: 60.0,
        height_mm: 40.0,
        gap_mm: 3.0,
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
    autostart: bool,
    default_printer: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopSettingsUpdate {
    lan_enabled: Option<bool>,
    autostart: Option<bool>,
}

fn desktop_settings(app: &AppHandle, agent: &Agent) -> Result<DesktopSettings> {
    let settings = agent.settings();
    Ok(DesktopSettings {
        lan_enabled: settings.lan_enabled,
        autostart: autostart_enabled(app)?,
        default_printer: settings.default_printer,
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
    if update.lan_enabled.is_some() {
        agent
            .update_settings(SettingsUpdate {
                lan_enabled: update.lan_enabled,
            })
            .await?;
    }
    desktop_settings(&app, &agent)
}

#[tauri::command]
pub fn get_logs(logs: State<'_, LogTail>) -> Vec<LogLine> {
    logs.snapshot()
}

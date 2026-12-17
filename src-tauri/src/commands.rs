//! IPC commands of the desktop window: thin wrappers around the agent and
//! `oneosx_print_agent::admin`, which the headless server's admin API calls
//! too. Shapes are mirrored in `ui/src/api.ts`. Rejections serialize as
//! `{code, message}` (`AgentError`).

use oneosx_print_agent::admin::{self, Overview};
use oneosx_print_agent::error::{AgentError, ErrorCode};
use oneosx_print_agent::logging::{LogLine, LogTail};
use oneosx_print_agent::model::{Capabilities, UiLanguage, deserialize_nullable};
use oneosx_print_agent::{
    Agent, ApprovedOrigin, Device, DiscoveredPrinter, HiddenPrinter, JobRecord, NewNetworkPrinter,
    OriginRequest, Pairing, Printer, PrinterUpdate, Settings, SettingsUpdate, UpdateStatus,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager as _, State};
use tauri_plugin_autostart::ManagerExt as _;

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

// Release builds run without a console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod assets;
mod commands;
mod i18n;
#[cfg(target_os = "macos")]
mod macos;
mod render;
mod tray;
#[cfg(windows)]
mod win32;

use std::path::PathBuf;
use std::sync::Arc;

use oneosx_print_agent::logging::{self, LogTail};
use oneosx_print_agent::{Agent, AgentOptions, Event, launcher_path, resolve_data_dir, system};
use tauri::{AppHandle, Emitter, Manager, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt as _};
use tokio::sync::broadcast::error::RecvError;

use crate::i18n::{Lang, Text};

const MAIN_WINDOW: &str = "main";
/// Passed by the OS autostart entry; the agent then starts in the tray.
const AUTOSTART_ARG: &str = "--autostart";
/// Matches `identifier` in tauri.conf.json, so the data lives where Tauri
/// itself would put it.
const APP_IDENTIFIER: &str = "com.oneosx.printagent";

fn main() {
    // The configured language is known once the agent has loaded its
    // configuration; dialogs before that follow the system.
    #[cfg(windows)]
    let lang = Lang::detect(None);

    #[cfg(windows)]
    if !win32::runtime_installed() {
        win32::show_error(
            lang.text(Text::WebView2MissingTitle),
            lang.text(Text::WebView2MissingBody),
        );
        std::process::exit(1);
    }

    let (data_dir, _portable) = data_dir();
    let (log_tail, _log_guard) = logging::init(&data_dir.join("logs"));
    let autostarted = std::env::args().any(|arg| arg == AUTOSTART_ARG);
    tracing::info!(version = oneosx_print_agent::VERSION, data_dir = %data_dir.display(), autostarted, "starting");

    let result = tauri::Builder::default()
        // Must be the first plugin: a second launch only brings the running
        // instance to the front and exits.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main_window(app);
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![AUTOSTART_ARG]),
        ))
        // External links (About page) open in the system browser; the
        // capability limits it to the project's own https URLs.
        .plugin(tauri_plugin_opener::init())
        // Save dialogs, opened by commands only: no capability grants the
        // web UI the plugin's own commands.
        .plugin(tauri_plugin_dialog::init())
        .manage(log_tail.clone())
        .setup(move |app| {
            let handle = app.handle().clone();
            let agent = tauri::async_runtime::block_on(Agent::start(AgentOptions {
                system: system::platform_backend(),
                data_dir,
                assets: Some(Arc::new(assets::EmbeddedAssets(handle.clone()))),
                html: Some(Arc::new(render::HtmlRenderer::new(&handle))),
                server: None,
                // Web pages may open the designer; see `forward_agent_events`.
                design: true,
            }))
            .inspect_err(|err| {
                tracing::error!(error = %err, "agent failed to start");
                #[cfg(windows)]
                win32::show_error(lang.text(Text::StartFailedTitle), &err.message);
            })?;
            forward_agent_events(&handle, &agent);
            forward_logs(&handle, &log_tail);
            let lang = Lang::detect(agent.settings().language);
            app.manage(agent);

            refresh_autostart_path(&handle);
            // Autostart begins in the menu bar only, without a Dock icon.
            #[cfg(target_os = "macos")]
            macos::show_in_dock(&handle, !autostarted);
            if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                window.set_title(lang.text(Text::AppName))?;
                if !autostarted {
                    window.show()?;
                }
            }
            tray::create(&handle, lang)?;
            Ok(())
        })
        .on_window_event(|window, event| match event {
            // Closing the window keeps the agent running in the tray; quitting
            // is only offered in the tray menu.
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                if let Err(err) = window.hide() {
                    tracing::warn!(error = %err, "cannot hide window");
                }
                #[cfg(target_os = "macos")]
                macos::show_in_dock(window.app_handle(), false);
            }
            // The taskbar may have switched between light and dark.
            WindowEvent::ThemeChanged(_) => tray::refresh_glyph(window.app_handle()),
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_overview,
            commands::check_updates,
            commands::list_printers,
            commands::get_capabilities,
            commands::add_network_printer,
            commands::discover_printers,
            commands::discover_bluetooth_printers,
            commands::bluetooth_gatt,
            commands::add_bluetooth_printer,
            commands::update_printer,
            commands::remove_printer,
            commands::list_hidden_printers,
            commands::restore_printer,
            commands::set_default_printer,
            commands::test_print,
            commands::list_jobs,
            commands::cancel_job,
            commands::list_origins,
            commands::revoke_origin,
            commands::list_origin_requests,
            commands::answer_origin_request,
            commands::list_devices,
            commands::create_pairing,
            commands::revoke_device,
            commands::get_settings,
            commands::update_settings,
            commands::get_logs,
            commands::submit_job,
            commands::preview_job,
            commands::job_thumbnail,
            commands::job_output,
            commands::save_job_output,
            commands::save_text_file,
            commands::render_barcode,
            commands::print_calibration_page,
            commands::get_design_request,
            commands::finish_design,
            commands::connect_peer,
            commands::peer_printers,
            commands::add_peer_printers,
            commands::get_relay,
            commands::set_relay,
            commands::create_relay_pairing,
            commands::set_printer_shared,
            commands::list_raw_ports,
            commands::add_raw_port,
            commands::remove_raw_port,
        ])
        .run(tauri::generate_context!());

    if let Err(err) = result {
        tracing::error!(error = %err, "desktop shell failed");
        std::process::exit(1);
    }
}

/// `data/` next to the executable (the `.AppImage` on Linux) in portable
/// mode, else the per-user config directory.
fn data_dir() -> (PathBuf, bool) {
    let exe = launcher_path().unwrap_or_default();
    let default_dir = dirs::config_dir()
        .map(|dir| dir.join(APP_IDENTIFIER))
        // No per-user config directory (rare, e.g. a stripped service
        // account): keep everything next to the executable.
        .unwrap_or_else(|| exe.with_file_name("data"));
    resolve_data_dir(&exe, default_dir)
}

/// Re-registers autostart on every launch so the entry follows the
/// executable after the user moves it.
fn refresh_autostart_path(app: &AppHandle) {
    let autolaunch = app.autolaunch();
    match autolaunch.is_enabled() {
        Ok(true) => {
            if let Err(err) = autolaunch.enable() {
                tracing::warn!(error = %err, "cannot refresh autostart entry");
            }
        }
        Ok(false) => {}
        Err(err) => tracing::warn!(error = %err, "cannot read autostart state"),
    }
}

fn forward_agent_events(app: &AppHandle, agent: &Agent) {
    let mut events = agent.subscribe();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    // Both need the user: the approval prompt, the designer.
                    if matches!(
                        event,
                        Event::OriginRequested { .. } | Event::DesignRequested { .. }
                    ) {
                        show_main_window(&app);
                    }
                    if let Err(err) = app.emit("agent-event", &event) {
                        tracing::warn!(error = %err, "cannot forward agent event");
                    }
                }
                // The UI reloads full lists on the next event of each kind;
                // a lagging receiver only drops intermediate states.
                Err(RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "agent event forwarder lagged");
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
}

fn forward_logs(app: &AppHandle, tail: &LogTail) {
    let mut lines = tail.subscribe();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match lines.recv().await {
                // Emitting must not log on failure: that would feed back
                // into this loop.
                Ok(line) => {
                    let _ = app.emit("log", &line);
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    });
}

pub(crate) fn show_main_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    #[cfg(target_os = "macos")]
    macos::show_in_dock(app, true);
    let shown = window
        .unminimize()
        .and_then(|()| window.show())
        .and_then(|()| window.set_focus());
    if let Err(err) = shown {
        tracing::warn!(error = %err, "cannot show window");
    }
    // After the Dock policy change above: an accessory app cannot activate.
    #[cfg(target_os = "macos")]
    macos::activate(app);
}

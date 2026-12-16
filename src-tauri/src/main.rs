// Release builds run without a console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod i18n;
mod service;
mod tray;
#[cfg(windows)]
mod webview2;

use tauri::{AppHandle, Manager, WindowEvent};
use tracing_subscriber::EnvFilter;

use crate::i18n::{Lang, Text};

const MAIN_WINDOW: &str = "main";

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let lang = Lang::detect();

    #[cfg(windows)]
    if !webview2::runtime_installed() {
        webview2::show_missing_dialog(lang);
        std::process::exit(1);
    }

    let result = tauri::Builder::default()
        // Must be the first plugin: a second launch only brings the running
        // instance to the front and exits.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main_window(app);
        }))
        .setup(move |app| {
            app.manage(service::start());
            if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                window.set_title(lang.text(Text::AppName))?;
            }
            tray::create(app.handle(), lang)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window keeps the agent running in the tray; quitting
            // is only offered in the tray menu.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                if let Err(err) = window.hide() {
                    tracing::warn!(error = %err, "cannot hide window");
                }
            }
        })
        .invoke_handler(tauri::generate_handler![service::service_status])
        .run(tauri::generate_context!());

    if let Err(err) = result {
        tracing::error!(error = %err, "desktop shell failed");
        std::process::exit(1);
    }
}

pub(crate) fn show_main_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    let shown = window
        .unminimize()
        .and_then(|()| window.show())
        .and_then(|()| window.set_focus());
    if let Err(err) = shown {
        tracing::warn!(error = %err, "cannot show window");
    }
}

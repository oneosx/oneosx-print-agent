//! `oneosx-print-server`: the print agent without a desktop, for a
//! Raspberry Pi, NAS or server acting as the LAN print server. It is managed
//! from a browser at `/admin/`, protected by an admin password.

mod api;
mod assets;
mod auth;
#[cfg(unix)]
mod chromium;
mod cli;
mod commands;
#[cfg(unix)]
mod pipe_fds;
mod store;
mod tls;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use oneosx_print_agent::logging::{self, LogTail};
use oneosx_print_agent::render::HtmlRenderer;
use oneosx_print_agent::{
    Agent, AgentOptions, ServerMode, ServiceStatus, launcher_path, resolve_data_dir, system,
};

use crate::api::AdminState;
use crate::auth::Admin;
use crate::cli::{Command, RunOptions};
use crate::store::PasswordStore;

/// Directory name under the user's configuration directory.
const DATA_DIR_NAME: &str = "oneosx-print-server";

fn main() -> ExitCode {
    let command = match cli::parse(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(err) => {
            eprintln!("oneosx-print-server: {err}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    match command {
        Command::Help => {
            println!("{}", cli::USAGE);
            ExitCode::SUCCESS
        }
        Command::Version => {
            println!("oneosx-print-server {}", oneosx_print_agent::VERSION);
            ExitCode::SUCCESS
        }
        Command::ResetPassword { data_dir } => reset_password(data_dir),
        Command::Run(options) => run(options),
    }
}

/// `--data-dir`, else `data/` next to the executable when it exists, else
/// the user's configuration directory.
fn data_dir(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir;
    }
    let exe = launcher_path().unwrap_or_default();
    let default_dir = dirs::config_dir()
        .map(|dir| dir.join(DATA_DIR_NAME))
        .unwrap_or_else(|| exe.with_file_name("data"));
    resolve_data_dir(&exe, default_dir).0
}

fn reset_password(data_dir_arg: Option<PathBuf>) -> ExitCode {
    let store = PasswordStore::new(&data_dir(data_dir_arg));
    match store.save(None) {
        Ok(()) => {
            println!(
                "Admin password cleared in {}. Restart the server; it prints a new setup code.",
                store.path().display()
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("oneosx-print-server: {}", err.message);
            ExitCode::FAILURE
        }
    }
}

fn run(options: RunOptions) -> ExitCode {
    let data_dir = data_dir(options.data_dir.clone());
    let (logs, _log_guard) = logging::init(&data_dir.join("logs"));
    tracing::info!(version = oneosx_print_agent::VERSION, data_dir = %data_dir.display(), "starting");
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            tracing::error!(error = %err, "cannot start the async runtime");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(serve(options, data_dir, logs)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %err, "server stopped");
            ExitCode::FAILURE
        }
    }
}

/// Runs until SIGINT or SIGTERM.
async fn serve(options: RunOptions, data_dir: PathBuf, logs: LogTail) -> Result<(), String> {
    let tls = options.tls.as_ref().map(tls::load).transpose()?;
    let secure = tls.is_some();
    let admin = {
        let store = PasswordStore::new(&data_dir);
        tokio::task::spawn_blocking(move || Admin::load(store, secure))
            .await
            .map_err(|err| err.to_string())?
            .map_err(|err| err.message)?
    };
    let admin = Arc::new(admin);

    let html = html_renderer();

    let routes = {
        let admin = Arc::clone(&admin);
        let logs = logs.clone();
        Arc::new(move |agent: &Agent| {
            api::router(AdminState {
                agent: agent.clone(),
                admin: Arc::clone(&admin),
                logs: logs.clone(),
            })
        })
    };
    let agent = Agent::start(AgentOptions {
        system: system::platform_backend(),
        data_dir,
        assets: Some(Arc::new(assets::EmbeddedAssets)),
        html,
        server: Some(ServerMode {
            port: options.port,
            tls,
            routes,
        }),
        // No designer window to show a page's design request in.
        design: false,
    })
    .await
    .map_err(|err| err.message)?;

    let port = match agent.service() {
        ServiceStatus::Running { port, .. } => port,
        ServiceStatus::Failed { error } => return Err(error.message),
    };
    let scheme = if secure { "https" } else { "http" };
    let address = match agent.service() {
        ServiceStatus::Running { addresses, .. } => addresses
            .first()
            .map_or_else(|| "localhost".to_owned(), ToString::to_string),
        ServiceStatus::Failed { .. } => "localhost".to_owned(),
    };
    tracing::info!("admin UI: {scheme}://{address}:{port}/admin/");
    if let Some(code) = admin.setup_code() {
        // A warning, so filtering logs down to warnings still shows it.
        tracing::warn!(
            "no admin password yet: open {scheme}://{address}:{port}/admin/ and enter setup code {code}"
        );
    }

    shutdown_signal().await;
    tracing::info!("stopping");
    // Withdraws shared printers from the LAN (blocks at most ~1 s).
    let stopping = agent.clone();
    let _ = tokio::task::spawn_blocking(move || stopping.shutdown()).await;
    Ok(())
}

/// A headless Chromium, Chrome or Edge from `PATH`. The server targets
/// Linux; other systems run it without HTML rendering.
fn html_renderer() -> Option<Arc<dyn HtmlRenderer>> {
    #[cfg(unix)]
    if let Some(renderer) = chromium::ChromiumRenderer::find() {
        tracing::info!(browser = %renderer.browser().display(), "HTML jobs render with a headless browser");
        return Some(Arc::new(renderer));
    }
    tracing::warn!("no Chromium, Chrome or Edge on PATH: HTML jobs are refused (html_unavailable)");
    None
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "cannot watch SIGTERM");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

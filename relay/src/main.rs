//! `oneosx-print-relay`: the self-hostable cloud relay of oneosx Print Agent.
//! Agents keep a WebSocket open to it; business backends and phone pages
//! post end-to-end encrypted envelopes, which it forwards to the agent and
//! answers with the agent's reply. It keeps no state beyond the open
//! connections and cannot read the envelopes. See docs/relay.md.

mod assets;
mod cli;
mod http;
mod hub;
mod limit;
mod protocol;
#[cfg(test)]
mod tests;
mod tls;

use std::io::IsTerminal as _;
use std::net::SocketAddr;
use std::process::ExitCode;

use axum::serve::ListenerExt as _;
use tokio::net::{TcpListener, TcpStream};
use tracing_subscriber::EnvFilter;

use crate::cli::{Command, RunOptions};
use crate::http::{AppState, Settings};

fn main() -> ExitCode {
    let command = match cli::parse(std::env::args_os().skip(1), |name| std::env::var_os(name)) {
        Ok(command) => command,
        Err(err) => {
            eprintln!("oneosx-print-relay: {err}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    match command {
        Command::Help => {
            println!("{}", cli::USAGE);
            ExitCode::SUCCESS
        }
        Command::Version => {
            println!("oneosx-print-relay {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Command::Run(options) => run(options),
    }
}

fn run(options: RunOptions) -> ExitCode {
    // Logs go to stderr (the journal under systemd). RUST_LOG overrides.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_ansi(std::io::stderr().is_terminal())
        .with_writer(std::io::stderr)
        .init();
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting");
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
    match runtime.block_on(serve(options)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %err, "relay stopped");
            ExitCode::FAILURE
        }
    }
}

/// Runs until SIGINT or SIGTERM.
async fn serve(options: RunOptions) -> Result<(), String> {
    let tls = options.tls.as_ref().map(tls::load).transpose()?;
    let listener = TcpListener::bind(options.listen)
        .await
        .map_err(|err| format!("cannot listen on {}: {err}", options.listen))?;
    let state = AppState::new(Settings::new(options.trust_proxy));
    let app = http::router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let scheme = if tls.is_some() { "https" } else { "http" };
    tracing::info!(
        listen = %options.listen,
        trust_proxy = options.trust_proxy,
        "listening for {scheme}"
    );
    let shutdown = {
        let state = state.clone();
        async move {
            shutdown_signal().await;
            tracing::info!("stopping");
            // Agent WebSockets are upgraded connections the server no longer
            // tracks: close them explicitly.
            state.shut_down();
        }
    };
    let served = match tls {
        None => {
            axum::serve(listener.tap_io(|stream| set_nodelay(stream)), app)
                .with_graceful_shutdown(shutdown)
                .await
        }
        Some(config) => {
            let listener = tls::TlsListener::new(listener, config)
                .tap_io(|stream| set_nodelay(stream.get_ref().0));
            axum::serve(listener, app)
                .with_graceful_shutdown(shutdown)
                .await
        }
    };
    served.map_err(|err| err.to_string())?;
    // Give the agent connections a moment to send their close frames.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while !state.hub.is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Ok(())
}

/// Requests and responses are single writes; do not delay them.
fn set_nodelay(stream: &TcpStream) {
    if let Err(err) = stream.set_nodelay(true) {
        tracing::trace!(error = %err, "cannot set TCP_NODELAY");
    }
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
                return;
            }
            Err(err) => tracing::warn!(error = %err, "cannot watch SIGTERM"),
        }
    }
    if let Err(err) = tokio::signal::ctrl_c().await {
        tracing::warn!(error = %err, "cannot watch Ctrl-C");
        std::future::pending::<()>().await;
    }
}

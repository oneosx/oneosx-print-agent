//! The agent facade used by the desktop shell, and its shared state.

use std::borrow::Cow;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::sync::broadcast;

use crate::access::{AccessState, ApprovedOrigin, Device, OriginRequest, Pairing};
use crate::config::{Config, ConfigStore};
use crate::error::{AgentError, ErrorCode};
use crate::events::Event;
use crate::job::{JobContent, JobRecord, JobRequest, Source};
use crate::model::Capabilities;
use crate::printers::{NewNetworkPrinter, Printer, PrinterCache, PrinterUpdate};
use crate::queue::JobStore;
use crate::render::HtmlRenderer;
use crate::server::{self, DEFAULT_PORTS, ServerHandle};
use crate::system::SystemPrinters;

const SYSTEM_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const NETWORK_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const EVENT_CAPACITY: usize = 256;

pub struct AgentOptions {
    /// Where `config.json` lives; see [`resolve_data_dir`].
    pub data_dir: PathBuf,
    /// `system::platform_backend(&data_dir)` in production.
    pub system: Box<dyn SystemPrinters>,
    /// Pages served at `/`, `/m/` and `/assets/*`; 404 when absent.
    pub assets: Option<Arc<dyn StaticAssets>>,
    /// Converts HTML jobs to PDF. Without it, HTML jobs fail with
    /// `render_failed`.
    pub html: Option<Arc<dyn crate::render::HtmlRenderer>>,
}

/// Static files served without authentication: the phone page and its
/// assets, embedded in the desktop shell.
pub trait StaticAssets: Send + Sync + 'static {
    /// `path` like "mobile.html" or "assets/index-abc.js". Returns bytes and MIME type.
    fn get(&self, path: &str) -> Option<(Cow<'static, [u8]>, String)>;
}

/// State of the HTTP service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ServiceStatus {
    Running {
        port: u16,
        /// Listening on all interfaces rather than loopback only.
        lan: bool,
        /// Non-loopback IPv4 addresses of this computer; empty unless `lan`.
        addresses: Vec<Ipv4Addr>,
    },
    Failed {
        error: AgentError,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub lan_enabled: bool,
    /// User-chosen default printer id; `None` follows the OS default.
    pub default_printer: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingsUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_enabled: Option<bool>,
}

/// Where the agent keeps its data: `<exe dir>/data` when that directory
/// exists (portable mode), else `default_dir`. Returns the directory and
/// whether it is portable.
pub fn resolve_data_dir(exe: &Path, default_dir: PathBuf) -> (PathBuf, bool) {
    match exe.parent().map(|dir| dir.join("data")) {
        Some(portable) if portable.is_dir() => (portable, true),
        _ => (default_dir, false),
    }
}

/// Listener state without the derived address list.
#[derive(Debug, Clone)]
pub(crate) enum ServiceState {
    Running { port: u16, lan: bool },
    Failed(AgentError),
}

/// Locks a mutex, recovering the data if a panicking thread poisoned it:
/// every critical section leaves the state consistent before it can panic.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Shared state. Lock order, when nesting: access → config → printers;
/// `jobs` is never held together with another lock.
pub(crate) struct Inner {
    pub(crate) data_dir: PathBuf,
    portable: bool,
    pub(crate) runtime: Handle,
    pub(crate) system: Arc<dyn SystemPrinters>,
    pub(crate) assets: Option<Arc<dyn StaticAssets>>,
    pub(crate) html: Option<Arc<dyn HtmlRenderer>>,
    events: broadcast::Sender<Event>,
    store: ConfigStore,
    pub(crate) config: Mutex<Config>,
    pub(crate) printers: Mutex<PrinterCache>,
    pub(crate) jobs: Mutex<JobStore>,
    pub(crate) access: Mutex<AccessState>,
    pub(crate) service: Mutex<ServiceState>,
    /// Serializes binds; holds the running listener.
    server: tokio::sync::Mutex<Option<ServerHandle>>,
    /// Ports to try, in order.
    ports: Vec<u16>,
}

impl Inner {
    pub(crate) fn emit(&self, event: Event) {
        // Fails only when nobody listens, which is fine.
        let _ = self.events.send(event);
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Applies `change` to a copy of the configuration, persists it and only
    /// then makes it current, so memory never runs ahead of the disk.
    pub(crate) fn update_config<T>(
        &self,
        change: impl FnOnce(&mut Config) -> Result<T, AgentError>,
    ) -> Result<T, AgentError> {
        let mut config = lock(&self.config);
        let mut next = config.clone();
        let out = change(&mut next)?;
        if next != *config {
            self.store.save(&next)?;
            *config = next;
        }
        Ok(out)
    }

    pub(crate) fn settings(&self) -> Settings {
        let config = lock(&self.config);
        Settings {
            lan_enabled: config.lan_enabled,
            default_printer: config.default_printer.clone(),
        }
    }

    pub(crate) fn service_status(&self) -> ServiceStatus {
        match &*lock(&self.service) {
            ServiceState::Running { port, lan } => ServiceStatus::Running {
                port: *port,
                lan: *lan,
                addresses: if *lan {
                    server::lan_addresses()
                } else {
                    Vec::new()
                },
            },
            ServiceState::Failed(error) => ServiceStatus::Failed {
                error: error.clone(),
            },
        }
    }

    /// (Re)starts the listener for `lan`, preferring the current port. The
    /// old listener is closed first so its port can be reused.
    async fn rebind(self: &Arc<Self>, slot: &mut Option<ServerHandle>, lan: bool) {
        let current = slot.as_ref().map(ServerHandle::port);
        if let Some(old) = slot.take() {
            old.stop().await;
        }
        let ports: Vec<u16> = current
            .into_iter()
            .chain(self.ports.iter().copied().filter(|&p| Some(p) != current))
            .collect();
        let ip = if lan {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        let state = match server::start(Arc::clone(self), ip, ports).await {
            Ok(handle) => {
                let port = handle.port();
                tracing::info!(%ip, port, "HTTP service listening");
                *slot = Some(handle);
                ServiceState::Running { port, lan }
            }
            Err(err) => {
                tracing::error!(%ip, error = %err, "HTTP service failed to start");
                ServiceState::Failed(err.into())
            }
        };
        *lock(&self.service) = state;
        self.emit(Event::Service {
            service: self.service_status(),
        });
    }
}

/// The running agent. Cheap to clone; all clones share one state. Runs
/// until the tokio runtime that started it shuts down.
#[derive(Clone)]
pub struct Agent {
    inner: Arc<Inner>,
}

impl Agent {
    /// Loads/creates config, starts workers, status polling and the HTTP server. Call inside a tokio runtime.
    ///
    /// A port problem does not fail the start: the agent runs and
    /// [`Agent::service`] reports it. Errors: `internal` when the data
    /// directory or the configuration cannot be read or created.
    pub async fn start(opts: AgentOptions) -> Result<Agent, AgentError> {
        Self::start_on(opts, DEFAULT_PORTS.collect()).await
    }

    pub(crate) async fn start_on(opts: AgentOptions, ports: Vec<u16>) -> Result<Agent, AgentError> {
        let AgentOptions {
            data_dir,
            system,
            assets,
            html,
        } = opts;
        let (config, portable) = {
            let data_dir = data_dir.clone();
            tokio::task::spawn_blocking(move || {
                std::fs::create_dir_all(&data_dir).map_err(|err| {
                    AgentError::new(
                        ErrorCode::Internal,
                        format!("cannot create {}: {err}", data_dir.display()),
                    )
                })?;
                let config = ConfigStore::new(&data_dir).load()?;
                Ok::<_, AgentError>((config, is_portable(&data_dir)))
            })
            .await
            .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))??
        };
        let lan = config.lan_enabled;
        let inner = Arc::new(Inner {
            store: ConfigStore::new(&data_dir),
            data_dir,
            portable,
            runtime: Handle::current(),
            system: Arc::from(system),
            assets,
            html,
            events: broadcast::channel(EVENT_CAPACITY).0,
            config: Mutex::new(config),
            printers: Mutex::new(PrinterCache::default()),
            jobs: Mutex::new(JobStore::default()),
            access: Mutex::new(AccessState::default()),
            service: Mutex::new(ServiceState::Failed(AgentError::new(
                ErrorCode::ListenFailed,
                "the service has not started yet",
            ))),
            server: tokio::sync::Mutex::new(None),
            ports,
        });
        // Printers are listed before the listener opens, so the first
        // request already sees them.
        inner.refresh_system().await;
        {
            let mut slot = inner.server.lock().await;
            inner.rebind(&mut slot, lan).await;
        }
        spawn_refresh_loops(&inner);
        tracing::info!(data_dir = %inner.data_dir.display(), portable, "agent started");
        Ok(Agent { inner })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.subscribe()
    }

    pub fn service(&self) -> ServiceStatus {
        self.inner.service_status()
    }

    /// All printers, network addresses included.
    pub fn printers(&self) -> Vec<Printer> {
        self.inner.printer_list()
    }

    pub fn add_network_printer(&self, p: NewNetworkPrinter) -> Result<Printer, AgentError> {
        self.inner.add_network_printer(p)
    }

    pub fn update_printer(&self, id: &str, u: PrinterUpdate) -> Result<Printer, AgentError> {
        self.inner.update_printer(id, u)
    }

    /// Errors: `system_printer_read_only` for system printers,
    /// `printer_not_found`.
    pub fn remove_printer(&self, id: &str) -> Result<(), AgentError> {
        self.inner.remove_printer(id)
    }

    /// Document capabilities of a printer. Network printers report
    /// `documents: false` until M3. Errors: `printer_not_found`.
    pub fn capabilities(&self, id: &str) -> Result<Capabilities, AgentError> {
        self.inner.capabilities(id)
    }

    /// Queues a one-page A4 test PDF on a system printer.
    /// Errors: `printer_not_found`, `documents_not_supported`.
    pub fn test_page(&self, id: &str) -> Result<JobRecord, AgentError> {
        let request = JobRequest {
            printer: Some(id.to_owned()),
            content: JobContent::Pdf {
                data: STANDARD.encode(crate::document::test_page_pdf()),
            },
            copies: None,
            idempotency_key: None,
            document_name: Some("Test page".to_owned()),
            options: None,
        };
        self.inner
            .submit_job(request, Source::Local)
            .map(|submitted| submitted.record)
    }

    pub fn set_default_printer(&self, id: Option<&str>) -> Result<(), AgentError> {
        self.inner.set_default_printer(id)
    }

    pub fn submit(&self, req: JobRequest, source: Source) -> Result<JobRecord, AgentError> {
        self.inner
            .submit_job(req, source)
            .map(|submitted| submitted.record)
    }

    /// Jobs of every source, newest first.
    pub fn jobs(&self) -> Vec<JobRecord> {
        self.inner.job_list(None)
    }

    /// Errors: `job_not_found`, `job_not_cancelable` once sending started.
    pub fn cancel_job(&self, id: &str) -> Result<JobRecord, AgentError> {
        self.inner.cancel_job(id)
    }

    pub fn origins(&self) -> Vec<ApprovedOrigin> {
        self.inner.origins()
    }

    pub fn origin_requests(&self) -> Vec<OriginRequest> {
        self.inner.origin_requests()
    }

    pub fn answer_origin_request(&self, id: &str, allow: bool) -> Result<(), AgentError> {
        self.inner.answer_origin_request(id, allow)
    }

    pub fn revoke_origin(&self, origin: &str) -> Result<(), AgentError> {
        self.inner.revoke_origin(origin)
    }

    pub fn devices(&self) -> Vec<Device> {
        self.inner.devices()
    }

    pub fn create_pairing(&self) -> Result<Pairing, AgentError> {
        self.inner.create_pairing()
    }

    pub fn revoke_device(&self, id: &str) -> Result<(), AgentError> {
        self.inner.revoke_device(id)
    }

    pub fn settings(&self) -> Settings {
        self.inner.settings()
    }

    /// Applies and persists settings. Changing `lanEnabled` (or any update
    /// while the service is down) rebinds the listener, preferring the
    /// current port; the outcome is reported by a `service` event.
    pub async fn update_settings(&self, u: SettingsUpdate) -> Result<Settings, AgentError> {
        let inner = &self.inner;
        let mut slot = inner.server.lock().await;
        let before = inner.settings();
        let lan = u.lan_enabled.unwrap_or(before.lan_enabled);
        if lan != before.lan_enabled {
            let worker = Arc::clone(inner);
            tokio::task::spawn_blocking(move || {
                worker.update_config(|config| {
                    config.lan_enabled = lan;
                    Ok(())
                })
            })
            .await
            .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))??;
        }
        let settings = inner.settings();
        if settings != before {
            tracing::info!(lan_enabled = settings.lan_enabled, "settings changed");
            inner.emit(Event::Settings {
                settings: settings.clone(),
            });
        }
        if !lan {
            inner.clear_pairings();
        }
        let failed = matches!(*lock(&inner.service), ServiceState::Failed(_));
        if lan != before.lan_enabled || failed {
            inner.rebind(&mut slot, lan).await;
        }
        Ok(settings)
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    /// Whether the data directory is the portable `<exe dir>/data`.
    pub fn portable(&self) -> bool {
        self.inner.portable
    }

    #[cfg(test)]
    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.inner
    }
}

fn is_portable(data_dir: &Path) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let (resolved, portable) = resolve_data_dir(&exe, PathBuf::new());
    portable
        && match (resolved.canonicalize(), data_dir.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}

fn spawn_refresh_loops(inner: &Arc<Inner>) {
    let system = Arc::downgrade(inner);
    inner.runtime.spawn(async move {
        let mut ticks = tokio::time::interval(SYSTEM_REFRESH_INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick fires at once; start already listed the printers.
        ticks.tick().await;
        loop {
            ticks.tick().await;
            let Some(inner) = system.upgrade() else {
                return;
            };
            inner.refresh_system().await;
        }
    });
    let network = Arc::downgrade(inner);
    inner.runtime.spawn(async move {
        let mut ticks = tokio::time::interval(NETWORK_REFRESH_INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            let Some(inner) = network.upgrade() else {
                return;
            };
            inner.refresh_network().await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_prefers_portable_directory_next_to_exe() {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("oneosx-print-agent.exe");
        let fallback = root.path().join("profile");
        assert_eq!(
            resolve_data_dir(&exe, fallback.clone()),
            (fallback.clone(), false)
        );
        // A plain file named `data` does not count.
        std::fs::write(root.path().join("data"), b"").unwrap();
        assert_eq!(
            resolve_data_dir(&exe, fallback.clone()),
            (fallback.clone(), false)
        );
        std::fs::remove_file(root.path().join("data")).unwrap();
        std::fs::create_dir(root.path().join("data")).unwrap();
        assert_eq!(
            resolve_data_dir(&exe, fallback),
            (root.path().join("data"), true)
        );
    }

    #[test]
    fn service_status_json() {
        let running = ServiceStatus::Running {
            port: 19100,
            lan: true,
            addresses: vec![Ipv4Addr::new(192, 168, 1, 23)],
        };
        assert_eq!(
            serde_json::to_value(running).unwrap(),
            serde_json::json!({"state": "running", "port": 19100, "lan": true, "addresses": ["192.168.1.23"]})
        );
        let failed = ServiceStatus::Failed {
            error: AgentError::new(
                ErrorCode::PortsExhausted,
                "ports 19100-19109 are all unavailable",
            ),
        };
        assert_eq!(
            serde_json::to_value(failed).unwrap(),
            serde_json::json!({"state": "failed", "error": {"code": "ports_exhausted", "message": "ports 19100-19109 are all unavailable"}})
        );
    }
}

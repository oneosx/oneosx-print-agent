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
use tokio::sync::{broadcast, watch};

use crate::access::{AccessState, ApprovedOrigin, Device, OriginRequest, Pairing};
use crate::bluetooth::{BluetoothPairing, BluetoothStatus};
use crate::bluetooth_printer::{BluetoothPrinterBackend, BluetoothPrinterClient};
use crate::config::{Config, ConfigStore};
use crate::discovery::{self, DiscoveredPrinter};
use crate::error::{AgentError, ErrorCode};
use crate::events::Event;
use crate::ids;
use crate::job::{JobContent, JobRecord, JobRequest, OutputInfo, Source};
use crate::model::{Capabilities, UiLanguage, deserialize_nullable};
use crate::preview::Preview;
use crate::printers::{
    BluetoothGattService, BluetoothPrinter, HiddenPrinter, Ipp, IppClient, NewBluetoothPrinter,
    NewNetworkPrinter, Printer, PrinterCache, PrinterUpdate,
};
use crate::queue::JobStore;
use crate::render::HtmlRenderer;
use crate::server::{self, DEFAULT_PORTS, ServerHandle};
use crate::system::SystemPrinters;
use crate::update::{self, ManifestSource, UpdateStatus};

const SYSTEM_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const NETWORK_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const EVENT_CAPACITY: usize = 256;

pub struct AgentOptions {
    /// Where `config.json` lives; see [`resolve_data_dir`].
    pub data_dir: PathBuf,
    /// `system::platform_backend()` in production.
    pub system: Box<dyn SystemPrinters>,
    /// Pages served at `/`, `/m/` and `/assets/*`; 404 when absent.
    pub assets: Option<Arc<dyn StaticAssets>>,
    /// Converts HTML jobs to PDF. Without it, HTML jobs are refused with
    /// `html_unavailable`.
    pub html: Option<Arc<dyn crate::render::HtmlRenderer>>,
    /// Headless server mode; `None` on the desktop.
    pub server: Option<ServerMode>,
    /// Web pages may open the template designer ([`Agent::design`]). Only
    /// a host that shows the designer sets it (the desktop shell); without
    /// it design requests fail with `design_unavailable`.
    pub design: bool,
}

/// How the headless server (`oneosx-print-server`) runs the HTTP service.
/// LAN access is always on: the stored setting is forced on at start and
/// [`Agent::update_settings`] refuses to turn it off.
pub struct ServerMode {
    /// Listen on this port only instead of [`DEFAULT_PORTS`].
    pub port: Option<u16>,
    /// Serve HTTPS with this configuration instead of HTTP.
    pub tls: Option<Arc<rustls::ServerConfig>>,
    /// Builds routes merged into the network listener (never into
    /// Bluetooth access), such as the admin API. They own `/` and must not
    /// overlap the agent's routes. Called whenever the listener (re)binds.
    pub routes: Arc<dyn Fn(&Agent) -> axum::Router + Send + Sync>,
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
    /// Bluetooth access: the agent advertises its service while on.
    pub bluetooth_enabled: bool,
    /// User-chosen default printer id; `None` follows the OS default.
    pub default_printer: Option<String>,
    /// Language of the desktop UI and the tray; `None` follows the system.
    pub language: Option<UiLanguage>,
    /// Check daily for a newer version; it is only reported, never
    /// installed.
    pub update_check: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingsUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_enabled: Option<bool>,
    /// `Some(true)` also retries a Bluetooth start that failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bluetooth_enabled: Option<bool>,
    /// `Some(None)` (JSON `null`) follows the system again.
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub language: Option<Option<UiLanguage>>,
    /// `Some(true)` also checks right away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_check: Option<bool>,
}

/// The file the user launched: the `.AppImage` file in a Linux AppImage
/// (whose executable runs from a read-only mount, see `APPIMAGE`), else the
/// executable. Portable `data/` lives next to it.
pub fn launcher_path() -> std::io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    if let Some(appimage) = std::env::var_os("APPIMAGE").filter(|path| !path.is_empty()) {
        return Ok(PathBuf::from(appimage));
    }
    std::env::current_exe()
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

/// Receives Bluetooth status changes, from any thread.
pub(crate) type StatusSink = Arc<dyn Fn(BluetoothStatus) + Send + Sync>;

/// Starts the Bluetooth service; the returned value keeps it running until
/// dropped. Blocking.
pub(crate) type BluetoothStarter = Arc<
    dyn Fn(axum::Router, Handle, &str, StatusSink) -> Result<Box<dyn Send>, AgentError>
        + Send
        + Sync,
>;

/// Transports that tests replace with fakes.
pub(crate) struct Backends {
    pub ipp: Arc<dyn IppClient>,
    pub bluetooth: BluetoothStarter,
    pub ble: Arc<dyn BluetoothPrinterClient>,
    pub releases: ManifestSource,
}

impl Backends {
    /// The real transports; `pairing` says who answers Bluetooth pairing
    /// requests.
    pub(crate) fn new(pairing: BluetoothPairing) -> Self {
        Self {
            ipp: Arc::new(Ipp),
            bluetooth: Arc::new(move |router, runtime, name: &str, on_status| {
                crate::bluetooth::start(router, runtime, name, pairing, on_status)
                    .map(|service| Box::new(service) as Box<dyn Send>)
            }),
            ble: Arc::new(BluetoothPrinterBackend),
            releases: Arc::new(update::fetch_manifest),
        }
    }
}

/// Bluetooth access: its status and, while it runs, the service.
pub(crate) struct BluetoothState {
    pub(crate) status: BluetoothStatus,
    service: Option<Box<dyn Send>>,
    /// Ends event streams of the router handed to the service.
    shutdown: Option<watch::Sender<bool>>,
    /// Incremented on every start and stop; status reports of an older
    /// service are ignored.
    generation: u64,
}

/// Locks a mutex, recovering the data if a panicking thread poisoned it:
/// every critical section leaves the state consistent before it can panic.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Shared state. Lock order, when nesting: access → config → printers;
/// `jobs` and `bluetooth` are never held together with another lock.
pub(crate) struct Inner {
    pub(crate) data_dir: PathBuf,
    portable: bool,
    pub(crate) runtime: Handle,
    pub(crate) system: Arc<dyn SystemPrinters>,
    pub(crate) ipp: Arc<dyn IppClient>,
    pub(crate) ble: Arc<dyn BluetoothPrinterClient>,
    bluetooth_starter: BluetoothStarter,
    pub(crate) bluetooth: Mutex<BluetoothState>,
    /// Serializes Bluetooth starts and stops.
    bluetooth_switch: tokio::sync::Mutex<()>,
    pub(crate) assets: Option<Arc<dyn StaticAssets>>,
    pub(crate) html: Option<Arc<dyn HtmlRenderer>>,
    releases: ManifestSource,
    update: Mutex<UpdateStatus>,
    /// Serializes update checks, so answers cannot arrive out of order.
    update_check: tokio::sync::Mutex<()>,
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
    pub(crate) ports: Vec<u16>,
    pub(crate) server_mode: Option<ServerMode>,
    pub(crate) designs: crate::design::Designs,
    pub(crate) raw_ports: crate::raw_port::RawPorts,
    pub(crate) share: crate::share::Share,
    /// Cloud relay connection; its lock may be held while taking `config`,
    /// never the reverse.
    pub(crate) relay: crate::relay::Relay,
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
            bluetooth_enabled: config.bluetooth_enabled,
            default_printer: config.default_printer.clone(),
            language: config.language,
            update_check: config.update_check,
        }
    }

    /// Fetches the release manifest and records the answer. A failure
    /// keeps a known newer version: it is still newer.
    pub(crate) async fn check_updates(&self) -> UpdateStatus {
        let _serial = self.update_check.lock().await;
        let releases = Arc::clone(&self.releases);
        let outcome = tokio::task::spawn_blocking(move || releases())
            .await
            .unwrap_or_else(|err| Err(err.to_string()))
            .and_then(|body| update::evaluate(&body, crate::VERSION));
        let mut state = lock(&self.update);
        let next = match outcome {
            Ok(status) => status,
            Err(message) => {
                tracing::warn!(error = %message, "update check failed");
                if matches!(*state, UpdateStatus::Available { .. }) {
                    return state.clone();
                }
                UpdateStatus::Failed { message }
            }
        };
        if *state != next {
            if let UpdateStatus::Available { version, .. } = &next {
                tracing::info!(%version, "a newer version is available");
            }
            *state = next.clone();
            // Sent under the lock so concurrent checks cannot reorder.
            self.emit(Event::Update {
                update: next.clone(),
            });
        }
        next
    }

    /// `oneosx-` + the first 4 hex chars of the install id.
    pub(crate) fn bluetooth_name(&self) -> String {
        let config = lock(&self.config);
        let id = config.install_id.as_deref().unwrap_or_default();
        format!("oneosx-{}", id.get(..4).unwrap_or(id))
    }

    pub(crate) fn bluetooth_status(&self) -> BluetoothStatus {
        lock(&self.bluetooth).status.clone()
    }

    /// Records a status of the service started as `generation` (`None`:
    /// whatever runs) and announces it when it changed.
    fn set_bluetooth_status(&self, generation: Option<u64>, status: BluetoothStatus) {
        let mut state = lock(&self.bluetooth);
        if generation.is_some_and(|g| g != state.generation) || state.status == status {
            return;
        }
        state.status = status.clone();
        // Sent under the lock so concurrent reports cannot reorder.
        self.emit(Event::Bluetooth { bluetooth: status });
    }

    /// Brings Bluetooth access in line with the setting: starts it when on
    /// and not running (or failed), stops it when off.
    pub(crate) async fn reconcile_bluetooth(self: &Arc<Self>) {
        let _switch = self.bluetooth_switch.lock().await;
        let wanted = lock(&self.config).bluetooth_enabled;
        let (running, failed) = {
            let state = lock(&self.bluetooth);
            (
                state.service.is_some(),
                matches!(state.status, BluetoothStatus::Unavailable { .. }),
            )
        };
        if wanted {
            if running && !failed {
                return;
            }
            self.stop_bluetooth().await;
            self.start_bluetooth().await;
        } else {
            self.stop_bluetooth().await;
            self.set_bluetooth_status(None, BluetoothStatus::Off);
        }
    }

    async fn stop_bluetooth(&self) {
        let (service, shutdown) = {
            let mut state = lock(&self.bluetooth);
            state.generation += 1;
            (state.service.take(), state.shutdown.take())
        };
        if let Some(shutdown) = shutdown {
            shutdown.send_replace(true);
        }
        if let Some(service) = service {
            // Platform teardown may block.
            if let Err(err) = tokio::task::spawn_blocking(move || drop(service)).await {
                tracing::error!(error = %err, "stopping Bluetooth access panicked");
            }
            tracing::info!("Bluetooth access stopped");
        }
    }

    async fn start_bluetooth(self: &Arc<Self>) {
        let name = self.bluetooth_name();
        let generation = {
            let mut state = lock(&self.bluetooth);
            state.generation += 1;
            state.generation
        };
        self.set_bluetooth_status(Some(generation), BluetoothStatus::Starting);
        let (shutdown, shutdown_rx) = watch::channel(false);
        let router = crate::http::router(Arc::clone(self), shutdown_rx, None);
        let weak = Arc::downgrade(self);
        let on_status: StatusSink = Arc::new(move |status| {
            if let Some(inner) = weak.upgrade() {
                inner.set_bluetooth_status(Some(generation), status);
            }
        });
        let starter = Arc::clone(&self.bluetooth_starter);
        let runtime = self.runtime.clone();
        let advertised = name.clone();
        let started =
            tokio::task::spawn_blocking(move || starter(router, runtime, &advertised, on_status))
                .await
                .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))
                .and_then(|result| result);
        match started {
            Ok(service) => {
                tracing::info!(%name, "Bluetooth access started");
                let mut state = lock(&self.bluetooth);
                state.service = Some(service);
                state.shutdown = Some(shutdown);
                // Unless the service already reported something newer.
                if state.status == BluetoothStatus::Starting {
                    let advertising = BluetoothStatus::Advertising { name, clients: 0 };
                    state.status = advertising.clone();
                    self.emit(Event::Bluetooth {
                        bluetooth: advertising,
                    });
                }
            }
            Err(error) => {
                tracing::warn!(code = ?error.code, error = %error.message, "Bluetooth access unavailable");
                self.set_bluetooth_status(Some(generation), BluetoothStatus::Unavailable { error });
            }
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
        let extra = self.server_mode.as_ref().map(|mode| {
            (mode.routes)(&Agent {
                inner: Arc::clone(self),
            })
        });
        let tls = self.server_mode.as_ref().and_then(|mode| mode.tls.clone());
        let state = match server::start(Arc::clone(self), ip, ports, extra, tls).await {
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
        let ports = match opts.server.as_ref().and_then(|mode| mode.port) {
            Some(port) => vec![port],
            None => DEFAULT_PORTS.collect(),
        };
        Self::start_on(opts, ports).await
    }

    pub(crate) async fn start_on(opts: AgentOptions, ports: Vec<u16>) -> Result<Agent, AgentError> {
        // Desktop environments run a pairing agent; headless servers do not.
        let pairing = if opts.server.is_some() {
            BluetoothPairing::JustWorks
        } else {
            BluetoothPairing::System
        };
        Self::start_with(opts, ports, Backends::new(pairing)).await
    }

    pub(crate) async fn start_with(
        opts: AgentOptions,
        ports: Vec<u16>,
        backends: Backends,
    ) -> Result<Agent, AgentError> {
        let AgentOptions {
            data_dir,
            system,
            assets,
            html,
            server: server_mode,
            design,
        } = opts;
        let force_lan = server_mode.is_some();
        let (config, portable) = {
            let data_dir = data_dir.clone();
            tokio::task::spawn_blocking(move || {
                std::fs::create_dir_all(&data_dir).map_err(|err| {
                    AgentError::new(
                        ErrorCode::Internal,
                        format!("cannot create {}: {err}", data_dir.display()),
                    )
                })?;
                let store = ConfigStore::new(&data_dir);
                let mut config = store.load()?;
                let mut changed = false;
                if config.install_id.is_none() {
                    config.install_id = Some(ids::hex(&ids::random_bytes::<16>()?));
                    changed = true;
                }
                if force_lan && !config.lan_enabled {
                    config.lan_enabled = true;
                    changed = true;
                }
                if changed {
                    store.save(&config)?;
                }
                Ok::<_, AgentError>((config, is_portable(&data_dir)))
            })
            .await
            .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))??
        };
        let lan = config.lan_enabled;
        let bluetooth = config.bluetooth_enabled;
        let inner = Arc::new(Inner {
            store: ConfigStore::new(&data_dir),
            data_dir,
            portable,
            runtime: Handle::current(),
            system: Arc::from(system),
            ipp: backends.ipp,
            ble: backends.ble,
            bluetooth_starter: backends.bluetooth,
            bluetooth: Mutex::new(BluetoothState {
                status: if bluetooth {
                    BluetoothStatus::Starting
                } else {
                    BluetoothStatus::Off
                },
                service: None,
                shutdown: None,
                generation: 0,
            }),
            bluetooth_switch: tokio::sync::Mutex::new(()),
            assets,
            html,
            releases: backends.releases,
            update: Mutex::new(UpdateStatus::Unknown),
            update_check: tokio::sync::Mutex::new(()),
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
            server_mode,
            designs: crate::design::Designs::new(design),
            raw_ports: crate::raw_port::RawPorts::default(),
            share: crate::share::Share::default(),
            relay: crate::relay::Relay::default(),
        });
        // Printers are listed before the listener opens, so the first
        // request already sees them.
        inner.refresh_system().await;
        {
            let mut slot = inner.server.lock().await;
            inner.rebind(&mut slot, lan).await;
        }
        // Nothing listened before, so no listener needs to stop.
        drop(inner.sync_raw_ports());
        crate::share::spawn(&inner);
        spawn_refresh_loops(&inner);
        if bluetooth {
            // Starting may take a while; the agent is usable meanwhile.
            let starting = Arc::clone(&inner);
            inner
                .runtime
                .spawn(async move { starting.reconcile_bluetooth().await });
        }
        // Connects in the background when enabled.
        inner.restart_relay();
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

    /// Adds a network printer. IPP printers must answer first (`ipps`:
    /// their certificate is trusted from now on). Blocks while the printer
    /// is contacted; call from a blocking thread.
    ///
    /// Errors: `invalid_printer_config`, and for IPP printers
    /// `connect_failed`, `connect_timeout`, `ipp_rejected`.
    pub fn add_network_printer(&self, p: NewNetworkPrinter) -> Result<Printer, AgentError> {
        self.inner.add_network_printer(p)
    }

    /// One-shot BLE scan (`duration` 1..=15 s). Nothing is added or saved.
    pub async fn discover_bluetooth_printers(
        &self,
        duration: Duration,
    ) -> Result<Vec<BluetoothPrinter>, AgentError> {
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || inner.discover_bluetooth_printers(duration))
            .await
            .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?
    }

    /// Connects to a selected BLE device and lists its GATT services and
    /// characteristics.
    pub async fn bluetooth_gatt(
        &self,
        device_id: &str,
    ) -> Result<Vec<BluetoothGattService>, AgentError> {
        let inner = Arc::clone(&self.inner);
        let device_id = device_id.to_owned();
        tokio::task::spawn_blocking(move || inner.bluetooth_gatt(&device_id))
            .await
            .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?
    }

    /// Validates and saves a selected BLE GATT printer.
    pub async fn add_bluetooth_printer(
        &self,
        p: NewBluetoothPrinter,
    ) -> Result<Printer, AgentError> {
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || inner.add_bluetooth_printer(p))
            .await
            .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?
    }

    /// Renames, re-profiles or re-addresses a printer; see
    /// [`PrinterUpdate`]. Blocks while an IPP printer is contacted; call
    /// from a blocking thread.
    pub fn update_printer(&self, id: &str, u: PrinterUpdate) -> Result<Printer, AgentError> {
        self.inner.update_printer(id, u)
    }

    /// Browses the LAN (mDNS) for IPP, IPPS and RAW printers for
    /// `duration` (1..=15 s). Nothing is added.
    ///
    /// Errors: `bad_request` for a duration out of range, `internal` when
    /// multicast DNS cannot be used.
    pub async fn discover_printers(
        &self,
        duration: Duration,
    ) -> Result<Vec<DiscoveredPrinter>, AgentError> {
        if !discovery::DURATION.contains(&duration) {
            return Err(AgentError::new(
                ErrorCode::BadRequest,
                "discovery takes 1 to 15 seconds",
            ));
        }
        let found = tokio::task::spawn_blocking(move || discovery::browse(duration))
            .await
            .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))??;
        let config = lock(&self.inner.config);
        Ok(discovery::merge(found, &config.network_printers))
    }

    /// Deletes a configured network or Bluetooth printer. A system printer cannot be deleted by
    /// the agent, so it is hidden instead: left out of every printer list
    /// and refused for jobs until [`Agent::restore_printer`]; the OS keeps
    /// it. Clears the default printer and a system printer's profile
    /// override when they refer to it.
    ///
    /// Errors: `printer_not_found`.
    pub fn remove_printer(&self, id: &str) -> Result<(), AgentError> {
        self.inner.remove_printer(id)
    }

    /// Hidden system printers the OS still reports, for an admin UI to
    /// offer restoring them. Changes come with a `printers` event.
    pub fn hidden_printers(&self) -> Vec<HiddenPrinter> {
        self.inner.hidden_printers()
    }

    /// Shows a hidden system printer again.
    /// Errors: `printer_not_found` when `id` is not hidden.
    pub fn restore_printer(&self, id: &str) -> Result<(), AgentError> {
        self.inner.restore_printer(id)
    }

    /// Pairs with another computer's agent using the link from its pairing
    /// dialog (`http://<ip>:<port>/m/#pair=<code>`, the only accepted
    /// form), stores it as a peer (address and device token; this
    /// computer's name is the device name there) and lists its printers.
    /// Pairing again with a known address renews that peer's token.
    ///
    /// Errors: `bad_request` (link), `connect_failed`, `connect_timeout`,
    /// `write_failed`, `pairing_code_invalid`.
    pub async fn connect_peer(
        &self,
        link: String,
    ) -> Result<crate::peer::PeerConnection, AgentError> {
        self.inner.connect_peer(link).await
    }

    /// Lists the printers of a stored peer (to add more later).
    ///
    /// Errors: `not_found`, `peer_unauthorized`, `connect_failed`,
    /// `connect_timeout`, `write_failed`.
    pub async fn peer_printers(
        &self,
        peer: String,
    ) -> Result<crate::peer::PeerConnection, AgentError> {
        self.inner.peer_printers(peer).await
    }

    /// Adds printers of a stored peer as network printers with protocol
    /// `agent` and returns them (already added ones as they are). Jobs for
    /// them are forwarded unchanged; the other agent renders, encodes and
    /// calibrates them. Removing the last printer of a peer forgets it.
    ///
    /// Errors: `not_found` (peer), `bad_request` (no printers),
    /// `printer_not_found` (not offered by the peer), `peer_unauthorized`,
    /// `connect_failed`, `connect_timeout`, `write_failed`.
    pub async fn add_peer_printers(
        &self,
        peer: String,
        printers: Vec<String>,
    ) -> Result<Vec<Printer>, AgentError> {
        self.inner.add_peer_printers(peer, printers).await
    }

    /// Document capabilities of a printer. RAW network printers accept
    /// documents once their profile has a command language and media.
    /// Errors: `printer_not_found`, `printer_offline` (IPP printer not
    /// reached yet).
    pub fn capabilities(&self, id: &str) -> Result<Capabilities, AgentError> {
        self.inner.capabilities(id)
    }

    /// Queues a one-page A4 test PDF.
    /// Errors: `printer_not_found`, `documents_not_supported`,
    /// `media_required`.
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

    /// Queues the calibration page (`calibration_page`): rulers,
    /// crosshairs and a 50 x 30 mm rectangle on the printer's media (RAW
    /// printers) or default paper, printed like any PDF so the printer's
    /// calibration applies. Reading the default paper may ask the OS
    /// spooler: call it off the async runtime.
    /// Errors: `printer_not_found`, `printer_offline` (IPP printer not
    /// reached yet), `documents_not_supported`, `media_required`, and those
    /// of submitting a job.
    pub fn print_calibration_page(&self, id: &str) -> Result<JobRecord, AgentError> {
        let printer = self
            .printers()
            .into_iter()
            .find(|printer| printer.id == id)
            .ok_or_else(|| {
                AgentError::new(ErrorCode::PrinterNotFound, format!("no printer {id:?}"))
            })?;
        let capabilities = self.capabilities(id)?;
        let page = crate::calibration_page::CalibrationPage::for_printer(&printer, &capabilities)?;
        let request = JobRequest {
            printer: Some(id.to_owned()),
            content: JobContent::Pdf {
                data: STANDARD.encode(page.pdf()?),
            },
            copies: None,
            idempotency_key: None,
            document_name: Some("Calibration page".to_owned()),
            options: None,
        };
        self.inner
            .submit_job(request, Source::Local)
            .map(|submitted| submitted.record)
    }

    /// Standalone SVG of one barcode as templates print it (for the
    /// designer). Errors: `invalid_barcode`, `invalid_template`.
    pub fn render_barcode(
        &self,
        request: &crate::template::BarcodeRequest,
    ) -> Result<String, AgentError> {
        crate::template::barcode_svg(request, None)
    }

    pub fn set_default_printer(&self, id: Option<&str>) -> Result<(), AgentError> {
        self.inner.set_default_printer(id)
    }

    pub fn submit(&self, req: JobRequest, source: Source) -> Result<JobRecord, AgentError> {
        self.inner
            .submit_job(req, source)
            .map(|submitted| submitted.record)
    }

    /// Page images of a document job without printing it. Validates like
    /// [`Self::submit`] (printer, options, template binding) and never
    /// queues anything. `max_pages` 1..=50, default 10.
    ///
    /// Command-language printers get the exact 1-bit pages at the profile's
    /// resolution (`exact: true`); other printers get gray (or color) pages
    /// at up to 150 dpi and 4 megapixels each.
    ///
    /// Errors: `preview_unavailable` for raw, text and label content,
    /// `bad_request` for `max_pages` out of range, plus the errors of
    /// submitting and `render_failed` / `html_unavailable` for HTML.
    pub async fn preview(
        &self,
        request: JobRequest,
        source: Source,
        max_pages: Option<u8>,
    ) -> Result<Preview, AgentError> {
        let _ = source;
        self.inner.preview(request, max_pages).await
    }

    /// Page-1 thumbnail (PNG) of a job. `source` limits it to that source's
    /// jobs; `None` sees every job.
    ///
    /// Errors: `job_not_found`, `output_unavailable` when none is kept.
    pub fn job_thumbnail(&self, id: &str, source: Option<&Source>) -> Result<Vec<u8>, AgentError> {
        self.inner.job_thumbnail(id, source).map(|png| png.to_vec())
    }

    /// What a job sent to its printer: the kind and size of the output and
    /// its bytes. `source` limits it to that source's jobs; `None` sees
    /// every job.
    ///
    /// Errors: `job_not_found`, `output_unavailable` when none is kept.
    pub fn job_output(
        &self,
        id: &str,
        source: Option<&Source>,
    ) -> Result<(OutputInfo, Arc<[u8]>), AgentError> {
        self.inner.job_output(id, source)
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

    /// State of Bluetooth access.
    pub fn bluetooth(&self) -> BluetoothStatus {
        self.inner.bluetooth_status()
    }

    /// Outcome of the last update check.
    pub fn update(&self) -> UpdateStatus {
        lock(&self.inner.update).clone()
    }

    /// Checks for a newer version now, whatever `updateCheck` says. Never
    /// fails: a failure is a status. Changes come as `update` events too.
    pub async fn check_updates(&self) -> UpdateStatus {
        self.inner.check_updates().await
    }

    /// Applies and persists settings. Changing `lanEnabled` (or any update
    /// while the service is down) rebinds the listener, preferring the
    /// current port; the outcome is reported by a `service` event. Giving
    /// `bluetoothEnabled` starts or stops Bluetooth access before this
    /// returns; the outcome is reported by `bluetooth` events (a failure to
    /// start is a status, not an error).
    pub async fn update_settings(&self, u: SettingsUpdate) -> Result<Settings, AgentError> {
        let inner = &self.inner;
        if inner.server_mode.is_some() && u.lan_enabled == Some(false) {
            return Err(AgentError::new(
                ErrorCode::BadRequest,
                "LAN access is always on in server mode",
            ));
        }
        let mut slot = inner.server.lock().await;
        let before = inner.settings();
        let lan = u.lan_enabled.unwrap_or(before.lan_enabled);
        let bluetooth = u.bluetooth_enabled.unwrap_or(before.bluetooth_enabled);
        let language = u.language.unwrap_or(before.language);
        let update_check = u.update_check.unwrap_or(before.update_check);
        if lan != before.lan_enabled
            || bluetooth != before.bluetooth_enabled
            || language != before.language
            || update_check != before.update_check
        {
            let worker = Arc::clone(inner);
            tokio::task::spawn_blocking(move || {
                worker.update_config(|config| {
                    config.lan_enabled = lan;
                    config.bluetooth_enabled = bluetooth;
                    config.language = language;
                    config.update_check = update_check;
                    Ok(())
                })
            })
            .await
            .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))??;
        }
        let settings = inner.settings();
        if settings != before {
            tracing::info!(
                lan_enabled = settings.lan_enabled,
                bluetooth_enabled = settings.bluetooth_enabled,
                language = ?settings.language,
                update_check = settings.update_check,
                "settings changed"
            );
            inner.emit(Event::Settings {
                settings: settings.clone(),
            });
        }
        // Codes are redeemed over the LAN or Bluetooth; with both off,
        // outstanding ones must not work later.
        if !lan && !bluetooth {
            inner.clear_pairings();
        }
        let failed = matches!(*lock(&inner.service), ServiceState::Failed(_));
        if lan != before.lan_enabled || failed {
            inner.rebind(&mut slot, lan).await;
        }
        if lan != before.lan_enabled {
            inner.reconcile_raw_ports().await;
        }
        drop(slot);
        if u.bluetooth_enabled.is_some() {
            inner.reconcile_bluetooth().await;
        }
        if update_check && !before.update_check {
            let checking = Arc::clone(inner);
            inner
                .runtime
                .spawn(async move { checking.check_updates().await });
        }
        Ok(settings)
    }

    /// Opens the template designer for a web page and resolves with the
    /// template the user saves. The request is shown by a `designRequested`
    /// event; every end of it by `designEnded`. Dropping the future (the
    /// page went away) ends the session.
    ///
    /// Errors: `origin_not_authorized` unless `source` is a web page,
    /// `design_unavailable` unless the host enabled designing,
    /// `bad_request` (title, data) or `invalid_template` for the input,
    /// `design_busy` while another request is open, `design_canceled` when
    /// the user cancels, `wait_timeout` after two hours.
    pub async fn design(
        &self,
        source: Source,
        input: crate::design::DesignInput,
    ) -> Result<crate::template::PrintTemplate, AgentError> {
        self.inner
            .design(source, input, crate::design::DESIGN_TIMEOUT)
            .await
    }

    /// The open design request, if any.
    pub fn design_request(&self) -> Option<crate::design::DesignRequest> {
        self.inner.design_request()
    }

    /// Answers the design request `id`: `Some` delivers the template to the
    /// page, `None` cancels. Validates the template (it may decode large
    /// images; call from a blocking thread).
    ///
    /// Errors: `invalid_template` (the request stays open),
    /// `design_canceled` when the request is no longer open,
    /// `design_unavailable` unless the host enabled designing.
    pub fn finish_design(
        &self,
        id: &str,
        template: Option<crate::template::PrintTemplate>,
    ) -> Result<(), AgentError> {
        self.inner.finish_design(id, template)
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    /// Whether the data directory is the portable `<exe dir>/data`.
    pub fn portable(&self) -> bool {
        self.inner.portable
    }

    /// Virtual RAW ports with their state. Changes come as `rawPorts`
    /// events.
    pub fn raw_ports(&self) -> Vec<crate::raw_port::RawPort> {
        self.inner.raw_port_list()
    }

    /// Adds a virtual RAW port: bytes a connection sends to it print
    /// unchanged on `printer`. A `lan` port listens on all interfaces, only
    /// while LAN access is on; otherwise on 127.0.0.1. A port that cannot be
    /// bound is still saved and reported as failed (`listen_failed` with the
    /// OS reason); it is retried on the next change. Writes the
    /// configuration file.
    ///
    /// Errors: `bad_request` (port 0, the agent's own HTTP port, or a port
    /// already configured), `printer_not_found`.
    pub fn add_raw_port(
        &self,
        port: crate::raw_port::NewRawPort,
    ) -> Result<crate::raw_port::RawPort, AgentError> {
        self.inner.add_raw_port(port)
    }

    /// Shares (or stops sharing) a printer on the LAN as an IPP Everywhere
    /// / AirPrint / Mopria printer. Allowed for every printer kind. Sharing
    /// is active (and advertised over multicast DNS) only while LAN access
    /// runs; it is remembered otherwise. Writes the configuration file and
    /// may read the printer's capabilities: call from a blocking thread.
    /// Emits a `printers` event.
    ///
    /// Errors: `printer_not_found`.
    pub fn set_printer_shared(&self, id: &str, shared: bool) -> Result<Printer, AgentError> {
        self.inner.set_printer_shared(id, shared)
    }

    /// Call before the process exits: withdraws the multicast DNS
    /// advertisement of shared printers so phones drop them right away.
    /// Blocks for at most about a second; later calls do nothing.
    pub fn shutdown(&self) {
        self.inner.stop_sharing();
    }

    /// Stops listening on a virtual RAW port (open connections end without
    /// a job) and forgets it. Errors: `not_found`.
    pub fn remove_raw_port(&self, id: &str) -> Result<(), AgentError> {
        self.inner.remove_raw_port(id)
    }

    /// Cloud relay settings and connection state.
    pub fn relay(&self) -> crate::relay::RelayInfo {
        self.inner.relay_info()
    }

    /// Sets the relay base URL (`https://host[:port][/path]`, no query or
    /// fragment; `http://` only for loopback hosts) and whether the agent
    /// connects. The URL is normalized (lowercase scheme and host, no
    /// trailing slash). Connecting or disconnecting starts right away;
    /// `relay` events report the progress. The first URL creates the
    /// agent's relay identity, which is kept when the URL changes.
    ///
    /// Errors: `bad_request` (URL).
    pub fn set_relay(
        &self,
        url: Option<String>,
        enabled: bool,
    ) -> Result<crate::relay::RelayInfo, AgentError> {
        self.inner.set_relay(url, enabled)
    }

    /// A one-time pairing link (and its QR code) for a phone page or a
    /// backend to pair over the relay; valid 10 minutes.
    ///
    /// Errors: `relay_not_configured` unless connected to the relay.
    pub fn create_relay_pairing(&self) -> Result<crate::relay::RelayPairing, AgentError> {
        self.inner.create_relay_pairing()
    }

    #[cfg(test)]
    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.inner
    }
}

fn is_portable(data_dir: &Path) -> bool {
    let Ok(exe) = launcher_path() else {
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
    let updates = Arc::downgrade(inner);
    inner.runtime.spawn(async move {
        tokio::time::sleep(update::FIRST_CHECK_DELAY).await;
        let mut ticks = tokio::time::interval(update::CHECK_INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            let Some(inner) = updates.upgrade() else {
                return;
            };
            if lock(&inner.config).update_check {
                inner.check_updates().await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeSystem, TestAgent, eventually};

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

    fn bluetooth(on: bool) -> SettingsUpdate {
        SettingsUpdate {
            bluetooth_enabled: Some(on),
            ..SettingsUpdate::default()
        }
    }

    fn advertising(name: &str, clients: u32) -> BluetoothStatus {
        BluetoothStatus::Advertising {
            name: name.to_owned(),
            clients,
        }
    }

    #[tokio::test]
    async fn bluetooth_follows_the_setting() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        assert_eq!(t.agent.bluetooth(), BluetoothStatus::Off);
        let mut events = t.agent.subscribe();
        let settings = t.agent.update_settings(bluetooth(true)).await.unwrap();
        assert!(settings.bluetooth_enabled);
        let install_id = lock(&t.agent.inner().config).install_id.clone().unwrap();
        let name = format!("oneosx-{}", &install_id[..4]);
        assert_eq!(t.bluetooth.name().as_deref(), Some(name.as_str()));
        assert_eq!(t.agent.bluetooth(), advertising(&name, 0));
        assert_eq!(t.bluetooth.running(), 1);
        let mut seen = Vec::new();
        while let Ok(event) = events.try_recv() {
            seen.push(event);
        }
        assert_eq!(
            seen,
            [
                Event::Settings {
                    settings: settings.clone()
                },
                Event::Bluetooth {
                    bluetooth: BluetoothStatus::Starting
                },
                Event::Bluetooth {
                    bluetooth: advertising(&name, 0)
                },
            ]
        );

        t.bluetooth.report(advertising(&name, 2));
        assert_eq!(t.agent.bluetooth(), advertising(&name, 2));
        // Enabling again keeps the running service.
        t.agent.update_settings(bluetooth(true)).await.unwrap();
        assert_eq!(t.bluetooth.starts(), 1);

        let settings = t.agent.update_settings(bluetooth(false)).await.unwrap();
        assert!(!settings.bluetooth_enabled);
        assert_eq!(t.agent.bluetooth(), BluetoothStatus::Off);
        assert_eq!(t.bluetooth.running(), 0);
        // Late reports of the stopped service change nothing.
        t.bluetooth.report(advertising(&name, 1));
        assert_eq!(t.agent.bluetooth(), BluetoothStatus::Off);
        let saved = std::fs::read_to_string(t.dir.path().join("config.json")).unwrap();
        assert!(saved.contains("\"bluetoothEnabled\": false"), "{saved}");
    }

    #[tokio::test]
    async fn failed_bluetooth_is_a_status_and_can_be_retried() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        t.bluetooth.fail_with(Some(AgentError::new(
            ErrorCode::BluetoothUnavailable,
            "Bluetooth is off",
        )));
        let settings = t.agent.update_settings(bluetooth(true)).await.unwrap();
        assert!(settings.bluetooth_enabled);
        assert!(matches!(
            t.agent.bluetooth(),
            BluetoothStatus::Unavailable { error } if error.code == ErrorCode::BluetoothUnavailable
        ));
        assert_eq!(t.bluetooth.running(), 0);
        assert_eq!(
            t.agent.create_pairing().unwrap_err().code,
            ErrorCode::LanDisabled
        );

        t.bluetooth.fail_with(None);
        t.agent.update_settings(bluetooth(true)).await.unwrap();
        assert!(matches!(
            t.agent.bluetooth(),
            BluetoothStatus::Advertising { .. }
        ));
        assert_eq!(t.bluetooth.starts(), 2);

        // A service that failed while running is replaced on the next try.
        t.bluetooth.report(BluetoothStatus::Unavailable {
            error: AgentError::new(ErrorCode::BluetoothUnavailable, "adapter removed"),
        });
        t.agent.update_settings(bluetooth(true)).await.unwrap();
        assert_eq!(t.bluetooth.starts(), 3);
        assert_eq!(t.bluetooth.running(), 1);
        assert!(matches!(
            t.agent.bluetooth(),
            BluetoothStatus::Advertising { .. }
        ));
    }

    #[tokio::test]
    async fn bluetooth_name_and_setting_survive_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let name = {
            let t = TestAgent::start(FakeSystem::new(&[])).await;
            t.agent.update_settings(bluetooth(true)).await.unwrap();
            std::fs::copy(
                t.dir.path().join("config.json"),
                dir.path().join("config.json"),
            )
            .unwrap();
            t.bluetooth.name().unwrap()
        };
        let t = TestAgent::start_in(FakeSystem::new(&[]), dir).await;
        eventually("Bluetooth to start with the agent", || {
            t.bluetooth.running() == 1
        })
        .await;
        assert_eq!(t.bluetooth.name(), Some(name.clone()));
        eventually("advertising", || {
            t.agent.bluetooth() == advertising(&name, 0)
        })
        .await;
    }

    #[tokio::test]
    async fn hidden_system_printers_leave_the_agent_until_restored() {
        use crate::job::JobContent;
        use crate::model::{CommandLanguage, PrinterProfile, PrinterState};

        let t = TestAgent::start(FakeSystem::new(&[
            ("Printer A", PrinterState::Ready),
            ("Printer B", PrinterState::Ready),
        ]))
        .await;
        let a = ids::system_printer_id("Printer A");
        let b = ids::system_printer_id("Printer B");
        let job = |printer: Option<&str>| JobRequest {
            printer: printer.map(str::to_owned),
            content: JobContent::Raw {
                data: "eA==".to_owned(),
            },
            copies: None,
            idempotency_key: None,
            document_name: None,
            options: None,
        };
        let zpl = PrinterProfile {
            language: CommandLanguage::Zpl,
            ..PrinterProfile::default()
        };
        t.agent
            .update_printer(
                &b,
                PrinterUpdate {
                    profile: Some(zpl.clone()),
                    ..PrinterUpdate::default()
                },
            )
            .unwrap();
        t.agent.set_default_printer(Some(&b)).unwrap();
        let mut events = t.agent.subscribe();

        // Hiding the chosen default clears it and drops its profile.
        t.agent.remove_printer(&b).unwrap();
        let ids_of =
            |agent: &Agent| -> Vec<String> { agent.printers().into_iter().map(|p| p.id).collect() };
        assert_eq!(ids_of(&t.agent), std::slice::from_ref(&a));
        assert_eq!(t.agent.settings().default_printer, None);
        assert!(!lock(&t.agent.inner().config).profiles.contains_key(&b));
        assert_eq!(
            t.agent.hidden_printers(),
            [HiddenPrinter {
                id: b.clone(),
                name: "Printer B".to_owned(),
            }]
        );
        let mut seen = Vec::new();
        while let Ok(event) = events.try_recv() {
            seen.push(event);
        }
        assert!(matches!(
            &seen[..],
            [Event::Settings { .. }, Event::Printers { .. }]
        ));
        for err in [
            t.agent.submit(job(Some(&b)), Source::Local).unwrap_err(),
            t.agent.capabilities(&b).unwrap_err(),
            t.agent.test_page(&b).unwrap_err(),
            t.agent.set_default_printer(Some(&b)).unwrap_err(),
            t.agent.remove_printer(&b).unwrap_err(),
        ] {
            assert_eq!(err.code, ErrorCode::PrinterNotFound);
        }

        // A hidden OS default leaves no default, not another printer.
        t.agent.remove_printer(&a).unwrap();
        assert!(t.agent.printers().is_empty());
        let err = t.agent.submit(job(None), Source::Local).unwrap_err();
        assert_eq!(err.code, ErrorCode::PrinterNotFound);
        t.agent.restore_printer(&b).unwrap();
        let printers = t.agent.printers();
        assert_eq!(printers.len(), 1);
        assert!(!printers[0].is_default);
        assert_eq!(printers[0].profile, PrinterProfile::default());
        let err = t.agent.submit(job(None), Source::Local).unwrap_err();
        assert_eq!(err.code, ErrorCode::PrinterNotFound);

        // Restoring announces the list and brings the OS default back.
        let mut events = t.agent.subscribe();
        t.agent.restore_printer(&a).unwrap();
        assert!(matches!(events.try_recv(), Ok(Event::Printers { .. })));
        assert_eq!(ids_of(&t.agent), [a.clone(), b.clone()]);
        assert!(t.agent.printers()[0].is_default);
        assert!(t.agent.hidden_printers().is_empty());
        assert_eq!(
            t.agent.restore_printer(&a).unwrap_err().code,
            ErrorCode::PrinterNotFound
        );
        t.agent.submit(job(None), Source::Local).unwrap();
    }

    #[tokio::test]
    async fn hidden_printers_survive_restarts_and_absence() {
        use crate::model::PrinterState;

        let dir = tempfile::tempdir().unwrap();
        let a = ids::system_printer_id("Printer A");
        {
            let t = TestAgent::start(FakeSystem::new(&[("Printer A", PrinterState::Ready)])).await;
            t.agent.remove_printer(&a).unwrap();
            std::fs::copy(
                t.dir.path().join("config.json"),
                dir.path().join("config.json"),
            )
            .unwrap();
        }
        // The OS no longer lists it: not offered for restore, still hidden.
        let t = TestAgent::start_in(FakeSystem::new(&[]), dir).await;
        assert!(t.agent.hidden_printers().is_empty());
        assert!(lock(&t.agent.inner().config).hidden_printers.contains(&a));
        let saved = std::fs::read_to_string(t.dir.path().join("config.json")).unwrap();
        let config = tempfile::tempdir().unwrap();
        std::fs::write(config.path().join("config.json"), saved).unwrap();
        // It reappears hidden.
        let t = TestAgent::start_in(
            FakeSystem::new(&[("Printer A", PrinterState::Ready)]),
            config,
        )
        .await;
        assert!(t.agent.printers().is_empty());
        assert_eq!(t.agent.hidden_printers().len(), 1);
    }

    #[test]
    fn settings_update_language_json() {
        let parse = |json| serde_json::from_str::<SettingsUpdate>(json).unwrap();
        assert_eq!(parse("{}").language, None);
        assert_eq!(parse(r#"{"language":null}"#).language, Some(None));
        assert_eq!(
            parse(r#"{"language":"pt-BR"}"#).language,
            Some(Some(UiLanguage::PtBr))
        );
        assert!(serde_json::from_str::<SettingsUpdate>(r#"{"language":"pt"}"#).is_err());
        let clear = SettingsUpdate {
            language: Some(None),
            ..SettingsUpdate::default()
        };
        assert_eq!(
            serde_json::to_value(&clear).unwrap(),
            serde_json::json!({"language": null})
        );
        assert_eq!(
            serde_json::to_value(SettingsUpdate::default()).unwrap(),
            serde_json::json!({})
        );
    }

    #[tokio::test]
    async fn language_is_persisted_and_cleared_by_null() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        assert_eq!(t.agent.settings().language, None);
        let language = |language| SettingsUpdate {
            language: Some(language),
            ..SettingsUpdate::default()
        };
        let settings = t
            .agent
            .update_settings(language(Some(UiLanguage::Ja)))
            .await
            .unwrap();
        assert_eq!(settings.language, Some(UiLanguage::Ja));
        assert_eq!(lock(&t.agent.inner().config).language, Some(UiLanguage::Ja));
        // Other updates leave it alone.
        let settings = t
            .agent
            .update_settings(SettingsUpdate::default())
            .await
            .unwrap();
        assert_eq!(settings.language, Some(UiLanguage::Ja));
        let settings = t.agent.update_settings(language(None)).await.unwrap();
        assert_eq!(settings.language, None);
        assert_eq!(lock(&t.agent.inner().config).language, None);
    }

    #[tokio::test]
    async fn pairing_codes_end_when_lan_and_bluetooth_are_off() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        t.agent.update_settings(bluetooth(true)).await.unwrap();
        let kept = t.agent.create_pairing().unwrap();
        let dropped = t.agent.create_pairing().unwrap();
        // LAN off alone keeps codes usable over Bluetooth.
        t.agent
            .update_settings(SettingsUpdate {
                lan_enabled: Some(false),
                ..SettingsUpdate::default()
            })
            .await
            .unwrap();
        t.agent.inner().pair(&kept.code, None).unwrap();
        t.agent.update_settings(bluetooth(false)).await.unwrap();
        assert_eq!(
            t.agent.inner().pair(&dropped.code, None).unwrap_err().code,
            ErrorCode::PairingCodeInvalid
        );
        assert_eq!(
            t.agent.create_pairing().unwrap_err().code,
            ErrorCode::LanDisabled
        );
    }

    #[tokio::test]
    async fn server_mode_serves_its_routes_over_tls_with_lan_forced_on() {
        use rustls::pki_types::{PrivateKeyDer, ServerName};
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["localhost".to_owned()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let server = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                PrivateKeyDer::Pkcs8(key.serialize_der().into()),
            )
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let agent = Agent::start_with(
            AgentOptions {
                data_dir: dir.path().to_path_buf(),
                system: Box::new(FakeSystem::new(&[])),
                assets: None,
                html: None,
                server: Some(ServerMode {
                    port: None,
                    tls: Some(Arc::new(server)),
                    routes: Arc::new(|_: &Agent| {
                        axum::Router::new().route("/", axum::routing::get(|| async { "admin" }))
                    }),
                }),
                design: false,
            },
            vec![0],
            Backends::new(BluetoothPairing::JustWorks),
        )
        .await
        .unwrap();
        assert!(agent.settings().lan_enabled);
        let ServiceStatus::Running {
            port, lan: true, ..
        } = agent.service()
        else {
            panic!("expected a LAN listener, got {:?}", agent.service());
        };
        assert_eq!(
            agent
                .update_settings(SettingsUpdate {
                    lan_enabled: Some(false),
                    ..SettingsUpdate::default()
                })
                .await
                .unwrap_err()
                .code,
            ErrorCode::BadRequest
        );

        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.der().clone()).unwrap();
        let client = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
        let get = |path: &'static str| {
            let connector = connector.clone();
            async move {
                let tcp = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                    .await
                    .unwrap();
                let name = ServerName::try_from("localhost").unwrap();
                let mut tls = connector.connect(name, tcp).await.unwrap();
                tls.write_all(
                    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
                let mut response = String::new();
                tls.read_to_string(&mut response).await.unwrap();
                response
            }
        };
        let root = get("/").await;
        assert!(root.starts_with("HTTP/1.1 200"), "{root}");
        assert!(root.ends_with("admin"), "the routes own /: {root}");
        let health = get("/api/v1/health").await;
        assert!(health.contains(crate::SERVICE_NAME), "{health}");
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

    fn update_events(events: &mut broadcast::Receiver<Event>) -> Vec<UpdateStatus> {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|event| match event {
                Event::Update { update } => Some(update),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn update_checks_report_a_newer_version_once() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        assert_eq!(t.agent.update(), UpdateStatus::Unknown);
        assert_eq!(t.agent.check_updates().await, UpdateStatus::UpToDate);

        let mut events = t.agent.subscribe();
        t.releases.publish("99.0.0");
        let available = UpdateStatus::Available {
            version: "99.0.0".to_owned(),
            url: "https://github.com/oneosx/oneosx-print-agent/releases/tag/v99.0.0".to_owned(),
        };
        assert_eq!(t.agent.check_updates().await, available);
        assert_eq!(t.agent.check_updates().await, available);
        assert_eq!(update_events(&mut events), std::slice::from_ref(&available));

        // Offline later: the newer version is still newer.
        t.releases.fail("offline");
        assert_eq!(t.agent.check_updates().await, available);
        assert_eq!(t.agent.update(), available);
        assert_eq!(update_events(&mut events), []);
    }

    #[tokio::test]
    async fn failed_update_checks_are_reported_until_one_succeeds() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        t.releases.fail("offline");
        let failed = UpdateStatus::Failed {
            message: "offline".to_owned(),
        };
        assert_eq!(t.agent.check_updates().await, failed);
        assert_eq!(
            serde_json::to_value(&failed).unwrap(),
            serde_json::json!({"state": "failed", "message": "offline"})
        );
        t.releases.publish(crate::VERSION);
        assert_eq!(t.agent.check_updates().await, UpdateStatus::UpToDate);
    }

    #[tokio::test]
    async fn turning_update_checks_back_on_checks_at_once() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        assert!(t.agent.settings().update_check, "on by default");
        let off = t
            .agent
            .update_settings(SettingsUpdate {
                update_check: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!off.update_check);
        let saved = std::fs::read_to_string(t.dir.path().join("config.json")).unwrap();
        assert!(saved.contains(r#""updateCheck": false"#), "{saved}");

        t.releases.publish("99.0.0");
        t.agent
            .update_settings(SettingsUpdate {
                update_check: Some(true),
                ..Default::default()
            })
            .await
            .unwrap();
        eventually("the check after turning it on", || {
            matches!(t.agent.update(), UpdateStatus::Available { .. })
        })
        .await;
    }
}

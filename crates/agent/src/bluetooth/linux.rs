//! Linux peripheral: BlueZ (5.62 or later) over the system D-Bus, with
//! `GattManager1` for the service and `LEAdvertisingManager1` for the
//! advertisement.
//!
//! One task on the agent's runtime owns the D-Bus connection: it registers
//! the GATT application and the advertisement, follows bluetoothd, the
//! adapter and the served device, and sends notifications. BlueZ calls the
//! exported objects from the connection's dispatcher, one call at a time and
//! in order, so frames reach the session in the order they were written.
//!
//! BlueZ sends a characteristic's notifications to every subscribed device;
//! a GATT server cannot address one of them. The agent therefore serves one
//! device at a time: the first device that writes a request while responses
//! are subscribed owns the session until it disconnects or nothing is
//! subscribed any more. Writes from other devices are refused like writes of
//! clients that have not subscribed.
//!
//! Headless servers have no pairing agent, so with
//! `BluetoothPairing::JustWorks` the
//! agent registers its own (no input, no output: Just Works only) as the
//! default one and keeps the adapter pairable while it advertises; it
//! accepts devices connected to the advertising adapter and restores the
//! adapter's pairing mode when it stops.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc as std_mpsc};
use std::time::Duration;

use futures_util::StreamExt;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use zbus::message::Type as MessageType;
use zbus::names::BusName;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, Message, MessageStream, interface};

use super::frame::{Frames, MIN_FRAME};
use super::session::Link;
use super::{
    BluetoothPairing, BluetoothStatus, Context, INFO_UUID, REQUEST_UUID, RESPONSE_UUID,
    SERVICE_UUID, info, unavailable,
};
use crate::agent::lock;
use crate::error::AgentError;

/// How long `start` waits for BlueZ to accept the service and the
/// advertisement.
const START_TIMEOUT: Duration = Duration::from_secs(15);
/// How long dropping the service waits for BlueZ to remove it, so a restart
/// does not race the old registration.
const STOP_TIMEOUT: Duration = Duration::from_secs(3);
/// Bound for every call to bluetoothd.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Quiet time after a BlueZ change before acting on it, so a burst (a
/// restart of bluetoothd, an adapter coming up) yields one status.
const SETTLE: Duration = Duration::from_millis(500);

const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const GATT_MANAGER: &str = "org.bluez.GattManager1";
const AGENT_MANAGER: &str = "org.bluez.AgentManager1";
const ADVERTISING_MANAGER: &str = "org.bluez.LEAdvertisingManager1";
const CHARACTERISTIC: &str = "org.bluez.GattCharacteristic1";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const ALREADY_EXISTS: &str = "org.bluez.Error.AlreadyExists";
const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";

const APP_PATH: &str = "/com/oneosx/PrintAgent/gatt";
const SERVICE_PATH: &str = "/com/oneosx/PrintAgent/gatt/service0";
const REQUEST_PATH: &str = "/com/oneosx/PrintAgent/gatt/service0/request";
const RESPONSE_PATH: &str = "/com/oneosx/PrintAgent/gatt/service0/response";
const INFO_PATH: &str = "/com/oneosx/PrintAgent/gatt/service0/info";
const ADVERTISEMENT_PATH: &str = "/com/oneosx/PrintAgent/advertisement0";
const AGENT_PATH: &str = "/com/oneosx/PrintAgent/agent";

const NOT_RUNNING: &str = "the Bluetooth service (bluetoothd) is not running";
const NOT_ALLOWED: &str =
    "this user may not use Bluetooth; add it to the \"bluetooth\" group and sign in again";
const NO_ADAPTER: &str = "no Bluetooth adapter was found";
const NOT_PERIPHERAL: &str = "this Bluetooth adapter cannot act as a Bluetooth LE peripheral";
const POWERED_OFF: &str = "Bluetooth is turned off";

/// A running peripheral; dropping it stops advertising and removes the
/// service.
pub(super) struct Peripheral {
    context: Arc<Context>,
    stop: Option<oneshot::Sender<()>>,
    /// Disconnects when the D-Bus task has finished.
    finished: std_mpsc::Receiver<()>,
}

impl Peripheral {
    pub(super) fn start(
        hub: super::session::Hub,
        runtime: &Handle,
        name: &str,
        pairing: BluetoothPairing,
        on_status: Arc<dyn Fn(BluetoothStatus) + Send + Sync>,
    ) -> Result<Self, AgentError> {
        let context = Arc::new(Context::new(hub, name.to_owned(), on_status));
        let (startup, started) = std_mpsc::sync_channel(1);
        let (stop, stopped) = oneshot::channel();
        let (finish, finished) = std_mpsc::channel();
        runtime.spawn(run(Arc::clone(&context), pairing, startup, stopped, finish));
        let peripheral = Self {
            context,
            stop: Some(stop),
            finished,
        };
        match started.recv_timeout(START_TIMEOUT) {
            Ok(Ok(())) => Ok(peripheral),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(unavailable(format!(
                "Bluetooth did not become ready within {} s",
                START_TIMEOUT.as_secs()
            ))),
        }
    }
}

impl Drop for Peripheral {
    fn drop(&mut self) {
        self.context.stop();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        // Returns early when the task ends; it never sends.
        let _ = self.finished.recv_timeout(STOP_TIMEOUT);
    }
}

async fn run(
    context: Arc<Context>,
    pairing: BluetoothPairing,
    startup: std_mpsc::SyncSender<Result<(), AgentError>>,
    mut stop: oneshot::Receiver<()>,
    _finish: std_mpsc::Sender<()>,
) {
    let connected = tokio::select! {
        biased;
        _ = &mut stop => return,
        connected = Server::connect(Arc::clone(&context), pairing) => connected,
    };
    let mut server = match connected {
        Ok(server) => server,
        Err(error) => {
            let _ = startup.send(Err(error));
            return;
        }
    };
    let started = tokio::select! {
        biased;
        _ = &mut stop => None,
        started = server.bring_up() => Some(started),
    };
    match started {
        Some(Ok(())) => {
            // `start` may have timed out and gone; dropping it stops us.
            let _ = startup.send(Ok(()));
            server.set_available();
            server.serve(&mut stop).await;
        }
        Some(Err(error)) => {
            let _ = startup.send(Err(error));
        }
        None => {}
    }
    server.shutdown().await;
}

/// Exported-object state shared with the D-Bus dispatcher.
struct Shared {
    context: Arc<Context>,
    clients: Mutex<Clients>,
    /// The served device's largest notification.
    frame_size: Arc<AtomicUsize>,
    output: mpsc::UnboundedSender<(u64, Frames)>,
}

impl Shared {
    fn write(
        &self,
        value: Vec<u8>,
        options: &HashMap<String, OwnedValue>,
    ) -> Result<(), GattError> {
        if option::<u16>(options, "offset").unwrap_or(0) != 0 {
            // Frames must fit one write; long writes are not supported.
            return Err(GattError::InvalidOffset(
                "long writes are not supported".into(),
            ));
        }
        let device = options
            .get("device")
            .and_then(|value| <&ObjectPath<'_>>::try_from(value).ok())
            .filter(|_| !self.context.is_stopped())
            .ok_or_else(|| GattError::NotPermitted("not serving requests".into()))?
            .as_str();
        let frame_size =
            option::<u16>(options, "mtu").map(|mtu| usize::from(mtu).saturating_sub(3));
        let hub = &self.context.hub;
        let joined = {
            let mut clients = lock(&self.clients);
            // Responses could not reach a device that has not subscribed,
            // and those of another device go to the one being served.
            let refused = !clients.notifying || (!hub.contains(device) && hub.clients() > 0);
            if refused {
                return Err(GattError::NotPermitted(
                    "subscribe to responses first; one device at a time".into(),
                ));
            }
            let joined = !hub.contains(device);
            if joined {
                clients.generation += 1;
                clients.session = Some(clients.generation);
                self.frame_size.store(MIN_FRAME, Ordering::Relaxed);
                let link = Arc::new(BluezLink {
                    generation: clients.generation,
                    frame_size: Arc::clone(&self.frame_size),
                    output: self.output.clone(),
                });
                hub.connect(device, link);
            }
            if let Some(frame_size) = frame_size {
                self.frame_size.store(frame_size, Ordering::Relaxed);
            }
            hub.deliver(device, value);
            joined
        };
        if joined {
            self.context.report_advertising();
        }
        Ok(())
    }

    fn start_notify(&self) {
        lock(&self.clients).notifying = true;
    }

    /// No device is subscribed any more.
    fn stop_notify(&self) {
        let mut clients = lock(&self.clients);
        clients.notifying = false;
        self.end_session(clients, None);
    }

    /// `device` disconnected or went away.
    fn disconnected(&self, device: &str) {
        let clients = lock(&self.clients);
        if self.context.hub.contains(device) {
            self.end_session(clients, Some(device));
        }
    }

    /// Ends the served session and stops accepting pairing; `unregistered`
    /// also forgets subscriptions, which BlueZ dropped with the application.
    fn reset(&self, unregistered: bool) {
        let mut clients = lock(&self.clients);
        if unregistered {
            clients.notifying = false;
        }
        clients.session = None;
        clients.advertising_on = None;
        self.context.hub.clear();
    }

    /// Answers a Just Works pairing request of `device`.
    async fn authorize(
        &self,
        connection: &Connection,
        device: &ObjectPath<'_>,
    ) -> Result<(), PairingError> {
        let adapter = lock(&self.clients).advertising_on.clone();
        let on_adapter = adapter
            .as_ref()
            .is_some_and(|adapter| is_device_of(device.as_str(), adapter.as_str()));
        // Only devices connected while the service is advertising: the
        // ones that reached it and need encryption for its requests.
        let accepted =
            on_adapter && !self.context.is_stopped() && is_connected(connection, device).await;
        if accepted {
            tracing::info!(device = device.as_str(), "accepted Bluetooth pairing");
            Ok(())
        } else {
            tracing::info!(device = device.as_str(), "rejected Bluetooth pairing");
            Err(PairingError::Rejected(
                "pairing is open only to devices using the print agent".into(),
            ))
        }
    }

    /// Ends `device`'s session, or any (there is at most one), and reports
    /// it.
    fn end_session(&self, mut clients: MutexGuard<'_, Clients>, device: Option<&str>) {
        let ended = clients.session.take().is_some();
        match device {
            Some(device) => {
                self.context.hub.disconnect(device);
            }
            None => self.context.hub.clear(),
        }
        drop(clients);
        if ended && !self.context.is_stopped() {
            self.context.report_advertising();
        }
    }

    /// Whether responses of session `generation` may still go out.
    fn is_current(&self, generation: u64) -> bool {
        let clients = lock(&self.clients);
        !self.context.is_stopped() && clients.notifying && clients.session == Some(generation)
    }
}

/// Who may send requests, given that responses reach every subscribed
/// device. The hub holds the served device's session.
#[derive(Debug, Default)]
struct Clients {
    /// Some device subscribed to responses (BlueZ called `StartNotify`).
    notifying: bool,
    /// Generation of the served session; responses of older ones are
    /// dropped.
    session: Option<u64>,
    generation: u64,
    /// The adapter advertising the service; pairing is accepted only for
    /// its devices, and only meanwhile.
    advertising_on: Option<OwnedObjectPath>,
}

/// Whether `device` is a device object of `adapter`
/// (`/org/bluez/hci0/dev_AA_BB_…` of `/org/bluez/hci0`).
fn is_device_of(device: &str, adapter: &str) -> bool {
    device
        .strip_prefix(adapter)
        .and_then(|rest| rest.strip_prefix("/dev_"))
        .is_some_and(|name| !name.is_empty() && !name.contains('/'))
}

async fn is_connected(connection: &Connection, device: &ObjectPath<'_>) -> bool {
    let reply = connection
        .call_method(
            Some(BLUEZ),
            device,
            Some(PROPERTIES),
            "Get",
            &(DEVICE, "Connected"),
        )
        .await;
    reply
        .ok()
        .and_then(|reply| reply.body().deserialize::<OwnedValue>().ok())
        .and_then(|value| bool::try_from(&value).ok())
        .unwrap_or(false)
}

/// Queues responses of one session for the D-Bus task.
struct BluezLink {
    generation: u64,
    frame_size: Arc<AtomicUsize>,
    output: mpsc::UnboundedSender<(u64, Frames)>,
}

impl Link for BluezLink {
    fn frame_size(&self) -> usize {
        self.frame_size.load(Ordering::Relaxed)
    }

    fn send(&self, frames: Frames) {
        let _ = self.output.send((self.generation, frames));
    }
}

/// Answers to pairing requests.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum PairingError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
}

/// The pairing agent of a headless server (`BluetoothPairing::JustWorks`): no
/// display, no input, so BlueZ only asks it to authorize Just Works
/// pairing.
struct PairingAgent(Arc<Shared>);

#[interface(name = "org.bluez.Agent1")]
impl PairingAgent {
    async fn request_authorization(
        &self,
        device: OwnedObjectPath,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), PairingError> {
        self.0.authorize(connection, &device).await
    }

    async fn request_confirmation(
        &self,
        device: OwnedObjectPath,
        _passkey: u32,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), PairingError> {
        self.0.authorize(connection, &device).await
    }

    fn request_pin_code(&self, _device: OwnedObjectPath) -> Result<String, PairingError> {
        Err(not_supported())
    }

    fn request_passkey(&self, _device: OwnedObjectPath) -> Result<u32, PairingError> {
        Err(not_supported())
    }

    fn display_pin_code(
        &self,
        _device: OwnedObjectPath,
        _pin_code: String,
    ) -> Result<(), PairingError> {
        Err(not_supported())
    }

    fn display_passkey(
        &self,
        _device: OwnedObjectPath,
        _passkey: u32,
        _entered: u16,
    ) -> Result<(), PairingError> {
        Err(not_supported())
    }

    /// Classic profiles (audio, files…) are not the agent's to allow.
    fn authorize_service(
        &self,
        _device: OwnedObjectPath,
        _uuid: String,
    ) -> Result<(), PairingError> {
        Err(PairingError::Rejected(
            "the print agent only authorizes its own Bluetooth LE service".into(),
        ))
    }

    fn cancel(&self) {}

    /// bluetoothd lets go of agents when it exits, which `NameOwnerChanged`
    /// already covers.
    fn release(&self) {}
}

fn not_supported() -> PairingError {
    PairingError::Rejected("only pairing without a code is supported".into())
}

/// Errors BlueZ maps to ATT errors.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum GattError {
    #[zbus(error)]
    ZBus(zbus::Error),
    /// ATT "Write Not Permitted".
    NotPermitted(String),
    /// ATT "Invalid Offset".
    InvalidOffset(String),
}

fn option<'a, T: TryFrom<&'a OwnedValue>>(
    options: &'a HashMap<String, OwnedValue>,
    key: &str,
) -> Option<T> {
    options.get(key).and_then(|value| T::try_from(value).ok())
}

fn static_path(path: &'static str) -> ObjectPath<'static> {
    ObjectPath::from_static_str_unchecked(path)
}

struct GattService;

#[interface(name = "org.bluez.GattService1", spawn = false)]
impl GattService {
    #[zbus(property(emits_changed_signal = "const"), name = "UUID")]
    fn uuid(&self) -> &str {
        SERVICE_UUID
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn primary(&self) -> bool {
        true
    }
}

/// Write only: BlueZ acknowledges every write to a characteristic that
/// also allows Write Without Response before the agent has seen it, so
/// refusals (not subscribed, another device served, long writes) could not
/// reach the client. Clients that send Write Commands anyway still work.
struct RequestCharacteristic(Arc<Shared>);

#[interface(name = "org.bluez.GattCharacteristic1", spawn = false)]
impl RequestCharacteristic {
    fn write_value(
        &self,
        value: Vec<u8>,
        options: HashMap<String, OwnedValue>,
    ) -> Result<(), GattError> {
        self.0.write(value, &options)
    }

    #[zbus(property(emits_changed_signal = "const"), name = "UUID")]
    fn uuid(&self) -> &str {
        REQUEST_UUID
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn service(&self) -> ObjectPath<'static> {
        static_path(SERVICE_PATH)
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn flags(&self) -> Vec<&str> {
        vec!["encrypt-write"]
    }
}

/// Responses only follow writes to the request characteristic, which
/// already require an encrypted link; subscribing requires one too, so only
/// paired devices receive the notifications BlueZ sends to every
/// subscriber.
struct ResponseCharacteristic(Arc<Shared>);

#[interface(name = "org.bluez.GattCharacteristic1", spawn = false)]
impl ResponseCharacteristic {
    fn start_notify(&self) {
        self.0.start_notify();
    }

    fn stop_notify(&self) {
        self.0.stop_notify();
    }

    #[zbus(property(emits_changed_signal = "const"), name = "UUID")]
    fn uuid(&self) -> &str {
        RESPONSE_UUID
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn service(&self) -> ObjectPath<'static> {
        static_path(SERVICE_PATH)
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn flags(&self) -> Vec<&str> {
        vec!["encrypt-notify"]
    }
}

struct InfoCharacteristic(Vec<u8>);

#[interface(name = "org.bluez.GattCharacteristic1", spawn = false)]
impl InfoCharacteristic {
    fn read_value(&self, options: HashMap<String, OwnedValue>) -> Result<Vec<u8>, GattError> {
        let offset = usize::from(option::<u16>(&options, "offset").unwrap_or(0));
        self.0
            .get(offset..)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| GattError::InvalidOffset("offset beyond the value".into()))
    }

    #[zbus(property(emits_changed_signal = "const"), name = "UUID")]
    fn uuid(&self) -> &str {
        INFO_UUID
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn service(&self) -> ObjectPath<'static> {
        static_path(SERVICE_PATH)
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn flags(&self) -> Vec<&str> {
        vec!["read"]
    }
}

struct Advertisement {
    name: String,
    released: mpsc::UnboundedSender<()>,
}

#[interface(name = "org.bluez.LEAdvertisement1", spawn = false)]
impl Advertisement {
    /// BlueZ removed the advertisement on its own.
    fn release(&self) {
        let _ = self.released.send(());
    }

    #[zbus(property(emits_changed_signal = "const"), name = "Type")]
    fn kind(&self) -> &str {
        "peripheral"
    }

    #[zbus(property(emits_changed_signal = "const"), name = "ServiceUUIDs")]
    fn service_uuids(&self) -> Vec<&str> {
        vec![SERVICE_UUID]
    }

    /// BlueZ puts the name into the scan response.
    #[zbus(property(emits_changed_signal = "const"))]
    fn local_name(&self) -> &str {
        &self.name
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn discoverable(&self) -> bool {
        true
    }
}

/// `GetManagedObjects` of bluetoothd: path → interface → properties.
type Objects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

/// The adapter to serve on.
#[derive(Debug, PartialEq, Eq)]
struct AdapterChoice {
    path: OwnedObjectPath,
    powered: bool,
    pairable: Pairable,
}

/// An adapter's pairing mode, saved to restore it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pairable {
    on: bool,
    /// Seconds until pairable mode ends; 0 = never.
    timeout: u32,
}

/// Picks a peripheral-capable adapter: powered ones first, then the one in
/// use, then the lowest path (`hci0`).
fn choose_adapter(
    objects: &Objects,
    current: Option<&OwnedObjectPath>,
) -> Result<AdapterChoice, &'static str> {
    let mut any_adapter = false;
    let mut best: Option<((bool, bool, &str), &OwnedObjectPath)> = None;
    for (path, interfaces) in objects {
        let Some(adapter) = interfaces.get(ADAPTER) else {
            continue;
        };
        any_adapter = true;
        if !interfaces.contains_key(GATT_MANAGER) || !interfaces.contains_key(ADVERTISING_MANAGER) {
            continue;
        }
        let powered = adapter
            .get("Powered")
            .and_then(|value| bool::try_from(value).ok())
            .unwrap_or(false);
        // Smaller sorts first.
        let rank = (!powered, current != Some(path), path.as_str());
        if best.is_none_or(|(best_rank, _)| rank < best_rank) {
            best = Some((rank, path));
        }
    }
    match best {
        Some(((off, _, _), path)) => {
            let property = |name: &str| objects.get(path)?.get(ADAPTER)?.get(name);
            Ok(AdapterChoice {
                path: path.clone(),
                powered: !off,
                pairable: Pairable {
                    on: property("Pairable")
                        .and_then(|value| bool::try_from(value).ok())
                        .unwrap_or(false),
                    timeout: property("PairableTimeout")
                        .and_then(|value| u32::try_from(value).ok())
                        .unwrap_or(0),
                },
            })
        }
        None if any_adapter => Err(NOT_PERIPHERAL),
        None => Err(NO_ADAPTER),
    }
}

/// A failed call to bluetoothd as the status error.
fn call_failed(error: &zbus::Error, context: &str) -> AgentError {
    match error_name(error) {
        Some(
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner",
        ) => unavailable(NOT_RUNNING),
        Some("org.freedesktop.DBus.Error.AccessDenied") => unavailable(NOT_ALLOWED),
        _ => unavailable(format!("{context}: {error}")),
    }
}

fn error_name(error: &zbus::Error) -> Option<&str> {
    match error {
        zbus::Error::MethodError(name, _, _) => Some(name.as_str()),
        _ => None,
    }
}

/// Signals the D-Bus task follows.
struct Signals {
    /// bluetoothd starting or stopping.
    owner: MessageStream,
    /// Adapters and devices appearing or going away.
    objects: MessageStream,
    /// Adapter properties (`Powered`).
    adapters: MessageStream,
    /// Device properties (`Connected`).
    devices: MessageStream,
}

impl Signals {
    async fn subscribe(connection: &Connection) -> zbus::Result<Self> {
        let from_bluez = || {
            MatchRule::builder()
                .msg_type(MessageType::Signal)
                .sender(BLUEZ)
        };
        let properties = |interface: &'static str| -> zbus::Result<MatchRule<'static>> {
            Ok(from_bluez()?
                .interface(PROPERTIES)?
                .member("PropertiesChanged")?
                .arg(0, interface)?
                .build())
        };
        let owner = MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender("org.freedesktop.DBus")?
            .interface("org.freedesktop.DBus")?
            .member("NameOwnerChanged")?
            .arg(0, BLUEZ)?
            .build();
        let objects = from_bluez()?.interface(OBJECT_MANAGER)?.build();
        Ok(Self {
            owner: MessageStream::for_match_rule(owner, connection, None).await?,
            objects: MessageStream::for_match_rule(objects, connection, None).await?,
            adapters: MessageStream::for_match_rule(properties(ADAPTER)?, connection, None).await?,
            devices: MessageStream::for_match_rule(properties(DEVICE)?, connection, None).await?,
        })
    }
}

enum Event {
    Stop,
    Notify(u64, Frames),
    Released,
    Signal(Message),
    Ignored,
    /// BlueZ has been quiet since the last change.
    Settled,
    /// The system bus connection ended.
    Lost,
}

/// Owns the D-Bus connection and the registrations with bluetoothd.
struct Server {
    context: Arc<Context>,
    connection: Connection,
    shared: Arc<Shared>,
    signals: Signals,
    outputs: mpsc::UnboundedReceiver<(u64, Frames)>,
    released: mpsc::UnboundedReceiver<()>,
    /// The adapter the registrations below belong to.
    adapter: Option<OwnedObjectPath>,
    application: bool,
    advertisement: bool,
    pairing: BluetoothPairing,
    /// Our pairing agent is registered (and the default one).
    agent: bool,
    /// The adapter's pairing mode before we made it pairable.
    pairable: Option<Pairable>,
    /// Last reported: advertising (`true`) or unavailable.
    available: bool,
    /// When to bring the registrations in line with BlueZ again.
    settle: Option<tokio::time::Instant>,
}

impl Server {
    async fn connect(context: Arc<Context>, pairing: BluetoothPairing) -> Result<Self, AgentError> {
        let connection = tokio::time::timeout(CALL_TIMEOUT, Connection::system())
            .await
            .unwrap_or_else(|_| Err(zbus::Error::Failure("timed out".into())))
            .map_err(|err| unavailable(format!("cannot connect to the system D-Bus: {err}")))?;
        let signals = Signals::subscribe(&connection)
            .await
            .map_err(|err| unavailable(format!("cannot follow Bluetooth events: {err}")))?;

        let (output, outputs) = mpsc::unbounded_channel();
        let (release, released) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            context: Arc::clone(&context),
            clients: Mutex::new(Clients::default()),
            frame_size: Arc::new(AtomicUsize::new(MIN_FRAME)),
            output,
        });
        let server = connection.object_server();
        let exported = async {
            server.at(SERVICE_PATH, GattService).await?;
            server
                .at(REQUEST_PATH, RequestCharacteristic(Arc::clone(&shared)))
                .await?;
            server
                .at(RESPONSE_PATH, ResponseCharacteristic(Arc::clone(&shared)))
                .await?;
            server.at(INFO_PATH, InfoCharacteristic(info())).await?;
            // After the tree is complete, so registering announces it once.
            server.at(APP_PATH, zbus::fdo::ObjectManager).await?;
            if pairing == BluetoothPairing::JustWorks {
                server
                    .at(AGENT_PATH, PairingAgent(Arc::clone(&shared)))
                    .await?;
            }
            server
                .at(
                    ADVERTISEMENT_PATH,
                    Advertisement {
                        name: context.name.clone(),
                        released: release,
                    },
                )
                .await
        };
        exported
            .await
            .map_err(|err| unavailable(format!("cannot export the Bluetooth service: {err}")))?;

        Ok(Self {
            context,
            connection,
            shared,
            signals,
            outputs,
            released,
            adapter: None,
            application: false,
            advertisement: false,
            pairing,
            agent: false,
            pairable: None,
            available: false,
            settle: None,
        })
    }

    /// Reports advertising and opens pairing to the adapter's devices.
    fn set_available(&mut self) {
        self.available = true;
        lock(&self.shared.clients).advertising_on = self.adapter.clone();
        self.context.report_advertising();
    }

    async fn serve(&mut self, stop: &mut oneshot::Receiver<()>) {
        loop {
            let signals = &mut self.signals;
            let settle = self.settle;
            let event = tokio::select! {
                biased;
                _ = &mut *stop => Event::Stop,
                output = self.outputs.recv() => match output {
                    Some((generation, frames)) => Event::Notify(generation, frames),
                    None => Event::Stop,
                },
                released = self.released.recv() => match released {
                    Some(()) => Event::Released,
                    None => Event::Stop,
                },
                message = signals.owner.next() => signal(message),
                message = signals.objects.next() => signal(message),
                message = signals.adapters.next() => signal(message),
                message = signals.devices.next() => signal(message),
                () = sleep_until(settle) => Event::Settled,
            };
            match event {
                Event::Stop => return,
                Event::Notify(generation, frames) => self.notify(generation, frames).await,
                Event::Released => {
                    self.advertisement = false;
                    self.schedule();
                }
                Event::Signal(message) => self.on_signal(&message),
                Event::Ignored => {}
                Event::Settled => {
                    self.settle = None;
                    self.resync().await;
                }
                Event::Lost => {
                    self.forget();
                    self.set_unavailable("lost the connection to the system D-Bus");
                    return;
                }
            }
        }
    }

    /// Sends one response as notifications, unless its session ended.
    async fn notify(&self, generation: u64, frames: Frames) {
        for frame in frames {
            if !self.shared.is_current(generation) {
                return;
            }
            let changed = HashMap::from([("Value", Value::from(frame))]);
            let sent = self
                .connection
                .emit_signal(
                    None::<BusName<'_>>,
                    RESPONSE_PATH,
                    PROPERTIES,
                    "PropertiesChanged",
                    &(CHARACTERISTIC, changed, Vec::<&str>::new()),
                )
                .await;
            if let Err(err) = sent {
                tracing::debug!(error = %err, "a Bluetooth notification failed");
                return;
            }
        }
    }

    /// Resyncs once BlueZ has been quiet for `SETTLE`.
    fn schedule(&mut self) {
        self.settle = Some(tokio::time::Instant::now() + SETTLE);
    }

    fn on_signal(&mut self, message: &Message) {
        let header = message.header();
        let (Some(interface), Some(member)) = (header.interface(), header.member()) else {
            return;
        };
        let path = header.path().map(|path| path.as_str()).unwrap_or_default();
        let body = message.body();
        match (interface.as_str(), member.as_str()) {
            ("org.freedesktop.DBus", "NameOwnerChanged") => {
                let Ok((_, _, owner)) = body.deserialize::<(&str, &str, &str)>() else {
                    return;
                };
                // bluetoothd forgot everything we registered.
                self.forget();
                if owner.is_empty() {
                    // Calling it now could start it again through D-Bus
                    // activation.
                    self.settle = None;
                    self.set_unavailable(NOT_RUNNING);
                } else {
                    self.schedule();
                }
            }
            (OBJECT_MANAGER, "InterfacesAdded") => {
                let Ok((_, interfaces)) = body
                    .deserialize::<(ObjectPath<'_>, HashMap<&str, HashMap<&str, OwnedValue>>)>()
                else {
                    return;
                };
                let relevant = [ADAPTER, GATT_MANAGER, ADVERTISING_MANAGER]
                    .iter()
                    .any(|name| interfaces.contains_key(name));
                if relevant && !self.available {
                    self.schedule();
                }
            }
            (OBJECT_MANAGER, "InterfacesRemoved") => {
                let Ok((removed, interfaces)) = body.deserialize::<(ObjectPath<'_>, Vec<&str>)>()
                else {
                    return;
                };
                if interfaces.contains(&DEVICE) {
                    self.shared.disconnected(removed.as_str());
                }
                let ours = self
                    .adapter
                    .as_ref()
                    .is_some_and(|adapter| adapter.as_str() == removed.as_str());
                let relevant = [ADAPTER, GATT_MANAGER, ADVERTISING_MANAGER]
                    .iter()
                    .any(|name| interfaces.contains(name));
                if ours && relevant {
                    self.forget();
                    self.schedule();
                }
            }
            (PROPERTIES, "PropertiesChanged") => {
                let Ok((changed_interface, changed, _)) =
                    body.deserialize::<(&str, HashMap<&str, OwnedValue>, Vec<&str>)>()
                else {
                    return;
                };
                match changed_interface {
                    ADAPTER => {
                        // BlueZ keeps the registrations across a power cycle
                        // (or releases the advertisement, see `Released`).
                        let ours = self
                            .adapter
                            .as_ref()
                            .is_none_or(|adapter| adapter.as_str() == path);
                        if changed.contains_key("Powered") && (ours || !self.available) {
                            self.schedule();
                        }
                    }
                    DEVICE => {
                        let connected = changed
                            .get("Connected")
                            .and_then(|value| bool::try_from(value).ok());
                        if connected == Some(false) {
                            self.shared.disconnected(path);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Brings the registrations in line with bluetoothd and the adapters,
    /// and reports the outcome.
    async fn resync(&mut self) {
        if self.context.is_stopped() {
            return;
        }
        match self.bring_up().await {
            Ok(()) => {
                if !self.available {
                    self.set_available();
                }
            }
            Err(error) => self.set_unavailable(error.message),
        }
    }

    async fn bring_up(&mut self) -> Result<(), AgentError> {
        let reply = self
            .call(
                &ObjectPath::from_static_str_unchecked("/"),
                OBJECT_MANAGER,
                "GetManagedObjects",
                &(),
            )
            .await
            .map_err(|err| call_failed(&err, "cannot list Bluetooth adapters"))?;
        let objects: Objects = reply
            .body()
            .deserialize()
            .map_err(|err| unavailable(format!("cannot list Bluetooth adapters: {err}")))?;
        let choice = choose_adapter(&objects, self.adapter.as_ref()).map_err(unavailable)?;
        if self.adapter.as_ref() != Some(&choice.path) {
            self.unregister().await;
            self.adapter = Some(choice.path.clone());
        }
        if !choice.powered {
            return Err(unavailable(POWERED_OFF));
        }
        let adapter = choice.path.as_ref();
        if self.pairing == BluetoothPairing::JustWorks {
            self.open_pairing(&adapter, choice.pairable)
                .await
                .map_err(|err| call_failed(&err, "cannot accept Bluetooth pairing"))?;
        }
        let no_options = HashMap::<&str, Value<'_>>::new();
        if !self.application {
            let registered = self
                .call(
                    &adapter,
                    GATT_MANAGER,
                    "RegisterApplication",
                    &(static_path(APP_PATH), &no_options),
                )
                .await;
            match registered {
                Ok(_) => {}
                // Still registered with an adapter that lost and regained
                // a manager interface.
                Err(err) if error_name(&err) == Some(ALREADY_EXISTS) => {}
                Err(err) => {
                    return Err(call_failed(
                        &err,
                        "cannot register the Bluetooth service (BlueZ 5.62 or later is required)",
                    ));
                }
            }
            self.application = true;
        }
        if !self.advertisement {
            let registered = self
                .call(
                    &adapter,
                    ADVERTISING_MANAGER,
                    "RegisterAdvertisement",
                    &(static_path(ADVERTISEMENT_PATH), &no_options),
                )
                .await;
            match registered {
                Ok(_) => {}
                Err(err) if error_name(&err) == Some(ALREADY_EXISTS) => {}
                Err(err) => return Err(call_failed(&err, "cannot start advertising")),
            }
            self.advertisement = true;
        }
        Ok(())
    }

    /// Registers the pairing agent as the default one and makes `adapter`
    /// pairable without a time limit (`was`: its mode until now).
    async fn open_pairing(&mut self, adapter: &ObjectPath<'_>, was: Pairable) -> zbus::Result<()> {
        if !self.agent {
            let manager = ObjectPath::from_static_str_unchecked("/org/bluez");
            let registered = self
                .call(
                    &manager,
                    AGENT_MANAGER,
                    "RegisterAgent",
                    &(static_path(AGENT_PATH), "NoInputNoOutput"),
                )
                .await;
            match registered {
                Ok(_) => {}
                Err(err) if error_name(&err) == Some(ALREADY_EXISTS) => {}
                Err(err) => return Err(err),
            }
            self.agent = true;
            self.call(
                &manager,
                AGENT_MANAGER,
                "RequestDefaultAgent",
                &(static_path(AGENT_PATH),),
            )
            .await?;
        }
        if self.pairable.is_none() {
            self.set_pairable(
                adapter,
                Pairable {
                    on: true,
                    timeout: 0,
                },
            )
            .await?;
            self.pairable = Some(was);
        }
        Ok(())
    }

    async fn set_pairable(&self, adapter: &ObjectPath<'_>, pairable: Pairable) -> zbus::Result<()> {
        // The timeout first: it starts counting when pairable mode turns on.
        self.call(
            adapter,
            PROPERTIES,
            "Set",
            &(ADAPTER, "PairableTimeout", Value::from(pairable.timeout)),
        )
        .await?;
        self.call(
            adapter,
            PROPERTIES,
            "Set",
            &(ADAPTER, "Pairable", Value::from(pairable.on)),
        )
        .await?;
        Ok(())
    }

    /// Removes the registrations from the current adapter and restores its
    /// pairing mode, best effort.
    async fn unregister(&mut self) {
        let Some(adapter) = self.adapter.clone() else {
            return;
        };
        let adapter = adapter.as_ref();
        if let Some(was) = self.pairable.take() {
            lock(&self.shared.clients).advertising_on = None;
            let _ = self.set_pairable(&adapter, was).await;
        }
        if std::mem::take(&mut self.advertisement) {
            let _ = self
                .call(
                    &adapter,
                    ADVERTISING_MANAGER,
                    "UnregisterAdvertisement",
                    &(static_path(ADVERTISEMENT_PATH),),
                )
                .await;
        }
        if std::mem::take(&mut self.application) {
            let _ = self
                .call(
                    &adapter,
                    GATT_MANAGER,
                    "UnregisterApplication",
                    &(static_path(APP_PATH),),
                )
                .await;
            self.shared.reset(true);
        }
    }

    /// Forgets the registrations: bluetoothd or the adapter went away and
    /// dropped them.
    fn forget(&mut self) {
        self.shared.reset(true);
        self.adapter = None;
        self.application = false;
        self.advertisement = false;
        self.agent = false;
        self.pairable = None;
    }

    async fn shutdown(mut self) {
        self.unregister().await;
        if std::mem::take(&mut self.agent) {
            let manager = ObjectPath::from_static_str_unchecked("/org/bluez");
            let _ = self
                .call(
                    &manager,
                    AGENT_MANAGER,
                    "UnregisterAgent",
                    &(static_path(AGENT_PATH),),
                )
                .await;
        }
        // bluetoothd also drops whatever is left when the connection closes.
        let _ = self.connection.close().await;
    }

    async fn call<B>(
        &self,
        path: &ObjectPath<'_>,
        interface: &str,
        method: &str,
        body: &B,
    ) -> zbus::Result<Message>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        let call = self
            .connection
            .call_method(Some(BLUEZ), path, Some(interface), method, body);
        tokio::time::timeout(CALL_TIMEOUT, call)
            .await
            .unwrap_or_else(|_| Err(zbus::Error::Failure("bluetoothd did not answer".into())))
    }

    fn set_unavailable(&mut self, message: impl Into<String>) {
        self.available = false;
        self.shared.reset(false);
        self.context.report_unavailable(message);
    }
}

async fn sleep_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

fn signal(message: Option<zbus::Result<Message>>) -> Event {
    match message {
        Some(Ok(message)) => Event::Signal(message),
        // A malformed message; the stream goes on.
        Some(Err(err)) => {
            tracing::debug!(error = %err, "ignored a D-Bus message");
            Event::Ignored
        }
        None => Event::Lost,
    }
}

#[cfg(test)]
mod tests {
    use super::super::session::Hub;
    use super::*;
    use crate::tunnel::{self, Dispatcher};

    fn value(value: impl Into<Value<'static>>) -> OwnedValue {
        OwnedValue::try_from(value.into()).unwrap()
    }

    fn adapter(objects: &mut Objects, path: &str, powered: bool, peripheral: bool) {
        let mut interfaces = HashMap::from([(
            ADAPTER.to_owned(),
            HashMap::from([
                ("Powered".to_owned(), value(powered)),
                ("Pairable".to_owned(), value(false)),
                ("PairableTimeout".to_owned(), value(180u32)),
            ]),
        )]);
        if peripheral {
            interfaces.insert(GATT_MANAGER.to_owned(), HashMap::new());
            interfaces.insert(ADVERTISING_MANAGER.to_owned(), HashMap::new());
        }
        objects.insert(OwnedObjectPath::try_from(path).unwrap(), interfaces);
    }

    fn path(path: &str) -> OwnedObjectPath {
        OwnedObjectPath::try_from(path).unwrap()
    }

    #[test]
    fn prefers_powered_then_current_then_first_adapter() {
        let mut objects = Objects::new();
        assert_eq!(choose_adapter(&objects, None), Err(NO_ADAPTER));
        adapter(&mut objects, "/org/bluez/hci0", false, false);
        assert_eq!(choose_adapter(&objects, None), Err(NOT_PERIPHERAL));

        adapter(&mut objects, "/org/bluez/hci1", false, true);
        adapter(&mut objects, "/org/bluez/hci2", false, true);
        let choice = choose_adapter(&objects, None).unwrap();
        assert_eq!(choice.path, path("/org/bluez/hci1"));
        assert!(!choice.powered);
        let current = path("/org/bluez/hci2");
        assert_eq!(
            choose_adapter(&objects, Some(&current)).unwrap().path,
            current
        );

        adapter(&mut objects, "/org/bluez/hci3", true, true);
        assert_eq!(
            choose_adapter(&objects, Some(&current)).unwrap(),
            AdapterChoice {
                path: path("/org/bluez/hci3"),
                powered: true,
                // Restored when the service stops.
                pairable: Pairable {
                    on: false,
                    timeout: 180,
                },
            }
        );
    }

    #[test]
    fn pairing_is_open_only_to_devices_of_the_advertising_adapter() {
        let adapter = "/org/bluez/hci0";
        assert!(is_device_of(
            "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF",
            adapter
        ));
        assert!(!is_device_of(
            "/org/bluez/hci1/dev_AA_BB_CC_DD_EE_FF",
            adapter
        ));
        assert!(!is_device_of(
            "/org/bluez/hci01/dev_AA_BB_CC_DD_EE_FF",
            adapter
        ));
        assert!(!is_device_of(
            "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0001",
            adapter
        ));
        assert!(!is_device_of("/org/bluez/hci0/dev_", adapter));
        assert!(!is_device_of(adapter, adapter));
    }

    fn shared() -> (Shared, mpsc::UnboundedReceiver<(u64, Frames)>) {
        let router = axum::Router::new().route(
            "/api/v1/health",
            axum::routing::get(|| async { axum::Json("x".repeat(100)) }),
        );
        let hub = Hub::new(
            Handle::current(),
            Dispatcher::new(router, &tunnel::BLUETOOTH),
        );
        let context = Arc::new(Context::new(hub, "oneosx-test".into(), Arc::new(|_| {})));
        let (output, outputs) = mpsc::unbounded_channel();
        let shared = Shared {
            context,
            clients: Mutex::default(),
            frame_size: Arc::new(AtomicUsize::new(MIN_FRAME)),
            output,
        };
        (shared, outputs)
    }

    fn options(device: &'static str, mtu: u16) -> HashMap<String, OwnedValue> {
        HashMap::from([
            (
                "device".to_owned(),
                value(ObjectPath::try_from(device).unwrap()),
            ),
            ("mtu".to_owned(), value(mtu)),
            ("link".to_owned(), value("LE")),
        ])
    }

    /// A complete request message in one frame.
    fn request() -> Vec<u8> {
        let message = br#"{"method":"GET","path":"/api/v1/health"}"#.to_vec();
        Frames::new(1, message, 512).next().unwrap()
    }

    #[tokio::test]
    async fn serves_one_subscribed_device_at_a_time() {
        let (shared, _outputs) = shared();
        let (a, b) = ("/org/bluez/hci0/dev_A", "/org/bluez/hci0/dev_B");
        let write = |device| shared.write(request(), &options(device, 100));
        // Responses could not reach anyone yet.
        assert!(matches!(write(a), Err(GattError::NotPermitted(_))));

        shared.start_notify();
        assert!(write(a).is_ok());
        assert!(write(a).is_ok());
        assert!(matches!(write(b), Err(GattError::NotPermitted(_))));
        assert_eq!(shared.context.hub.clients(), 1);

        shared.disconnected(b);
        assert!(shared.context.hub.contains(a));
        shared.disconnected(a);
        assert!(write(b).is_ok());
        assert!(shared.context.hub.contains(b));

        shared.stop_notify();
        assert_eq!(shared.context.hub.clients(), 0);
        assert!(matches!(write(b), Err(GattError::NotPermitted(_))));
    }

    #[tokio::test]
    async fn responses_use_the_mtu_and_end_with_the_session() {
        let (shared, mut outputs) = shared();
        let device = "/org/bluez/hci0/dev_A";
        shared.start_notify();
        shared.write(request(), &options(device, 50)).unwrap();
        let (generation, mut frames) = outputs.recv().await.unwrap();
        assert!(shared.is_current(generation));
        // ATT MTU 50 leaves 47 bytes per notification.
        assert_eq!(frames.next().unwrap().len(), 47);

        shared.disconnected(device);
        assert!(!shared.is_current(generation));
        let mut offset = options(device, 50);
        offset.insert("offset".to_owned(), value(5u16));
        assert!(matches!(
            shared.write(request(), &offset),
            Err(GattError::InvalidOffset(_))
        ));
    }

    #[test]
    fn maps_bus_errors_to_actionable_messages() {
        let reply = |name: &str| {
            let call = Message::method_call("/", "GetManagedObjects")
                .unwrap()
                .build(&())
                .unwrap();
            zbus::Error::MethodError(
                zbus::names::OwnedErrorName::try_from(name).unwrap(),
                None,
                call,
            )
        };
        let message = |name: &str| call_failed(&reply(name), "context").message;
        assert_eq!(
            message("org.freedesktop.DBus.Error.ServiceUnknown"),
            NOT_RUNNING
        );
        assert_eq!(
            message("org.freedesktop.DBus.Error.AccessDenied"),
            NOT_ALLOWED
        );
        assert!(message("org.bluez.Error.Failed").starts_with("context: "));
    }
}

//! macOS peripheral: `CBPeripheralManager` on a private serial dispatch
//! queue. Every CoreBluetooth call and delegate callback runs on that queue.
#![allow(unsafe_code)]

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, Message, define_class, msg_send};
use objc2_core_bluetooth::{
    CBATTError, CBATTRequest, CBAdvertisementDataLocalNameKey, CBAdvertisementDataServiceUUIDsKey,
    CBAttributePermissions, CBCentral, CBCharacteristic, CBCharacteristicProperties, CBManager,
    CBManagerAuthorization, CBManagerState, CBMutableCharacteristic, CBMutableService,
    CBPeripheralManager, CBPeripheralManagerDelegate, CBService, CBUUID,
};
use objc2_foundation::{NSArray, NSBundle, NSData, NSDictionary, NSError, NSString};

use super::frame::Frames;
use super::session::{Hub, Link};
use super::{
    BluetoothStatus, Context, INFO_UUID, REQUEST_UUID, RESPONSE_UUID, SERVICE_UUID, info,
    unavailable,
};
use crate::error::AgentError;

/// How long `start` waits for the radio, the permission prompt and the
/// advertisement to come up.
const START_TIMEOUT: Duration = Duration::from_secs(30);

const USAGE_DESCRIPTION_KEY: &str = "NSBluetoothAlwaysUsageDescription";

/// A value that is only used on the peripheral manager's queue.
struct OnQueue<T>(T);

// SAFETY: the wrapped Objective-C objects are only messaged on the
// manager's serial queue (or before the manager exists). Other threads only
// move, retain or release them, and Objective-C reference counting is
// thread-safe.
unsafe impl<T> Send for OnQueue<T> {}
// SAFETY: see `Send`; shared references are never dereferenced off the queue.
unsafe impl<T> Sync for OnQueue<T> {}

impl<T: Clone> Clone for OnQueue<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

/// A running peripheral; dropping it stops advertising and removes the
/// service.
pub(super) struct Peripheral {
    context: Arc<Context>,
    queue: DispatchRetained<DispatchQueue>,
    delegate: OnQueue<Retained<Delegate>>,
    manager: OnQueue<Retained<CBPeripheralManager>>,
}

impl Peripheral {
    pub(super) fn start(
        hub: Hub,
        name: &str,
        on_status: Arc<dyn Fn(BluetoothStatus) + Send + Sync>,
    ) -> Result<Self, AgentError> {
        // Without the usage description macOS terminates the process on
        // first Bluetooth use instead of asking the user.
        let key = NSString::from_str(USAGE_DESCRIPTION_KEY);
        if NSBundle::mainBundle()
            .objectForInfoDictionaryKey(&key)
            .is_none()
        {
            return Err(unavailable(format!(
                "the executable has no {USAGE_DESCRIPTION_KEY} in its Info.plist"
            )));
        }
        // SAFETY: a class property without preconditions.
        let authorization = unsafe { CBManager::authorization_class() };
        if authorization == CBManagerAuthorization::Denied
            || authorization == CBManagerAuthorization::Restricted
        {
            return Err(unavailable(NOT_ALLOWED));
        }

        let context = Arc::new(Context::new(hub, name.to_owned(), on_status));
        let (startup, started) = mpsc::sync_channel(1);
        let queue = DispatchQueue::new(
            "com.oneosx.print-agent.bluetooth",
            DispatchQueueAttr::SERIAL,
        );
        let delegate = Delegate::new(Ivars {
            context: Arc::clone(&context),
            queue: queue.clone(),
            startup: RefCell::new(Some(startup)),
            state: RefCell::new(State::default()),
        });
        // SAFETY: the delegate implements the protocol and is kept alive by
        // `Peripheral` (the manager only holds it weakly); events arrive on
        // our serial queue, which outlives the manager.
        let manager = unsafe {
            CBPeripheralManager::initWithDelegate_queue_options(
                CBPeripheralManager::alloc(),
                Some(ProtocolObject::from_ref(&*delegate)),
                Some(&queue),
                None,
            )
        };
        let peripheral = Self {
            context,
            queue,
            delegate: OnQueue(delegate),
            manager: OnQueue(manager),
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
        let manager = self.manager.clone();
        let delegate = self.delegate.clone();
        // Asynchronous, so dropping never waits on (or deadlocks with) the
        // queue.
        self.queue.exec_async(move || {
            let (manager, delegate) = (manager, delegate);
            // SAFETY: running on the manager's queue.
            unsafe {
                if manager.0.state() == CBManagerState::PoweredOn {
                    manager.0.stopAdvertising();
                    manager.0.removeAllServices();
                }
                manager.0.setDelegate(None);
            }
            // Releases the links, which reference the delegate.
            delegate.0.reset();
        });
    }
}

const NOT_ALLOWED: &str = "this app is not allowed to use Bluetooth; allow it in System Settings → Privacy & Security → Bluetooth";

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Phase {
    /// No service published (startup, or after the radio went away).
    #[default]
    Idle,
    Adding,
    Starting,
    Advertising,
}

#[derive(Default)]
struct State {
    phase: Phase,
    response: Option<Retained<CBMutableCharacteristic>>,
    centrals: HashMap<String, Central>,
}

/// A subscribed central and its outgoing notifications.
struct Central {
    central: Retained<CBCentral>,
    link: Arc<MacLink>,
    /// A frame the transmit queue refused; sent first when it has room.
    pending: Option<Vec<u8>>,
    queue: VecDeque<Frames>,
}

impl Central {
    fn next_frame(&mut self) -> Option<Vec<u8>> {
        if let Some(frame) = self.pending.take() {
            return Some(frame);
        }
        while let Some(frames) = self.queue.front_mut() {
            if let Some(frame) = frames.next() {
                return Some(frame);
            }
            self.queue.pop_front();
        }
        None
    }
}

struct Ivars {
    context: Arc<Context>,
    /// The manager's queue.
    queue: DispatchRetained<DispatchQueue>,
    /// Answers `Peripheral::start` once.
    startup: RefCell<Option<mpsc::SyncSender<Result<(), AgentError>>>>,
    state: RefCell<State>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Delegate` does
    // not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "OneosxPrintAgentPeripheralDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl CBPeripheralManagerDelegate for Delegate {
        #[unsafe(method(peripheralManagerDidUpdateState:))]
        fn did_update_state(&self, manager: &CBPeripheralManager) {
            self.state_changed(manager);
        }

        #[unsafe(method(peripheralManager:didAddService:error:))]
        fn did_add_service(
            &self,
            manager: &CBPeripheralManager,
            _service: &CBService,
            error: Option<&NSError>,
        ) {
            self.service_added(manager, error);
        }

        #[unsafe(method(peripheralManagerDidStartAdvertising:error:))]
        fn did_start_advertising(&self, _manager: &CBPeripheralManager, error: Option<&NSError>) {
            self.advertising_started(error);
        }

        #[unsafe(method(peripheralManager:central:didSubscribeToCharacteristic:))]
        fn did_subscribe(
            &self,
            manager: &CBPeripheralManager,
            central: &CBCentral,
            characteristic: &CBCharacteristic,
        ) {
            self.subscribed(manager, central, characteristic);
        }

        #[unsafe(method(peripheralManager:central:didUnsubscribeFromCharacteristic:))]
        fn did_unsubscribe(
            &self,
            _manager: &CBPeripheralManager,
            central: &CBCentral,
            characteristic: &CBCharacteristic,
        ) {
            self.unsubscribed(central, characteristic);
        }

        #[unsafe(method(peripheralManager:didReceiveWriteRequests:))]
        fn did_receive_write_requests(
            &self,
            manager: &CBPeripheralManager,
            requests: &NSArray<CBATTRequest>,
        ) {
            self.write_requests(manager, requests);
        }

        #[unsafe(method(peripheralManagerIsReadyToUpdateSubscribers:))]
        fn is_ready_to_update_subscribers(&self, manager: &CBPeripheralManager) {
            self.drain(manager);
        }
    }
);

impl Delegate {
    fn new(ivars: Ivars) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ivars);
        // SAFETY: `NSObject`'s designated initializer.
        unsafe { msg_send![super(this), init] }
    }

    fn context(&self) -> &Context {
        &self.ivars().context
    }

    /// Answers `start` if it is still waiting. `false` when it already
    /// returned, so the outcome is a runtime status change instead.
    fn finish_start(&self, result: Result<(), AgentError>) -> bool {
        let Some(startup) = self.ivars().startup.borrow_mut().take() else {
            return false;
        };
        // `start` may have timed out and gone; nothing to tell then.
        let _ = startup.send(result);
        true
    }

    /// Forgets the published service and every central.
    fn reset(&self) {
        let state = std::mem::take(&mut *self.ivars().state.borrow_mut());
        self.context().hub.clear();
        drop(state);
    }

    fn fail(&self, message: String) {
        self.reset();
        if !self.finish_start(Err(unavailable(message.clone()))) {
            self.context().report_unavailable(message);
        }
    }

    fn state_changed(&self, manager: &CBPeripheralManager) {
        if self.context().is_stopped() {
            return;
        }
        // SAFETY: running on the manager's queue.
        let state = unsafe { manager.state() };
        let message = match state {
            CBManagerState::PoweredOn => {
                self.publish(manager);
                return;
            }
            CBManagerState::Unknown | CBManagerState::Resetting => {
                // Transient; a definite state follows.
                if self.ivars().state.borrow().phase != Phase::Idle {
                    self.reset();
                    self.context().report(BluetoothStatus::Starting);
                }
                return;
            }
            CBManagerState::PoweredOff => "Bluetooth is turned off",
            CBManagerState::Unauthorized => NOT_ALLOWED,
            CBManagerState::Unsupported => "this Mac cannot act as a Bluetooth LE peripheral",
            _ => "Bluetooth is in an unknown state",
        };
        self.fail(message.to_owned());
    }

    fn publish(&self, manager: &CBPeripheralManager) {
        {
            let mut state = self.ivars().state.borrow_mut();
            if state.phase != Phase::Idle {
                return;
            }
            state.phase = Phase::Adding;
        }
        let uuid = |uuid: &str| {
            // SAFETY: a valid UUID string.
            unsafe { CBUUID::UUIDWithString(&NSString::from_str(uuid)) }
        };
        let info = NSData::with_bytes(&info());
        // SAFETY: running on the manager's queue; the characteristics are
        // configured as CoreBluetooth requires (a static value only on the
        // read-only characteristic).
        let (service, response) = unsafe {
            let request = CBMutableCharacteristic::initWithType_properties_value_permissions(
                CBMutableCharacteristic::alloc(),
                &uuid(REQUEST_UUID),
                CBCharacteristicProperties::Write
                    | CBCharacteristicProperties::WriteWithoutResponse,
                None,
                CBAttributePermissions::WriteEncryptionRequired,
            );
            // Responses only follow writes to `request`, which already
            // require an encrypted link.
            let response = CBMutableCharacteristic::initWithType_properties_value_permissions(
                CBMutableCharacteristic::alloc(),
                &uuid(RESPONSE_UUID),
                CBCharacteristicProperties::Notify,
                None,
                CBAttributePermissions::ReadEncryptionRequired,
            );
            let info = CBMutableCharacteristic::initWithType_properties_value_permissions(
                CBMutableCharacteristic::alloc(),
                &uuid(INFO_UUID),
                CBCharacteristicProperties::Read,
                Some(&info),
                CBAttributePermissions::Readable,
            );
            let service = CBMutableService::initWithType_primary(
                CBMutableService::alloc(),
                &uuid(SERVICE_UUID),
                true,
            );
            let characteristics: [&CBCharacteristic; 3] = [&request, &response, &info];
            service.setCharacteristics(Some(&NSArray::from_slice(&characteristics)));
            // A previous radio session may have left our service behind.
            manager.stopAdvertising();
            manager.removeAllServices();
            manager.addService(&service);
            (service, response)
        };
        drop(service);
        self.ivars().state.borrow_mut().response = Some(response);
    }

    fn service_added(&self, manager: &CBPeripheralManager, error: Option<&NSError>) {
        if self.context().is_stopped() {
            return;
        }
        if let Some(error) = error {
            self.fail(format!(
                "cannot add the Bluetooth service: {}",
                error.localizedDescription()
            ));
            return;
        }
        self.ivars().state.borrow_mut().phase = Phase::Starting;
        let name = NSString::from_str(&self.context().name);
        // SAFETY: a valid UUID string.
        let service = unsafe { CBUUID::UUIDWithString(&NSString::from_str(SERVICE_UUID)) };
        let services = NSArray::from_retained_slice(&[service]);
        // SAFETY: the keys are CoreBluetooth's immutable string constants;
        // the values have the types `startAdvertising:` documents for them.
        unsafe {
            let keys: [&NSString; 2] = [
                CBAdvertisementDataLocalNameKey,
                CBAdvertisementDataServiceUUIDsKey,
            ];
            let values: [&AnyObject; 2] = [&name, &services];
            let advertisement = NSDictionary::from_slices(&keys, &values);
            manager.startAdvertising(Some(&advertisement));
        }
    }

    fn advertising_started(&self, error: Option<&NSError>) {
        if self.context().is_stopped() {
            return;
        }
        if let Some(error) = error {
            self.fail(format!(
                "cannot start advertising: {}",
                error.localizedDescription()
            ));
            return;
        }
        self.ivars().state.borrow_mut().phase = Phase::Advertising;
        self.finish_start(Ok(()));
        self.context().report_advertising();
    }

    fn subscribed(
        &self,
        manager: &CBPeripheralManager,
        central: &CBCentral,
        characteristic: &CBCharacteristic,
    ) {
        if self.context().is_stopped() || !is_uuid(characteristic, RESPONSE_UUID) {
            return;
        }
        let key = central_key(central);
        let link = {
            let mut state = self.ivars().state.borrow_mut();
            if state.centrals.contains_key(&key) {
                return;
            }
            let link = Arc::new(MacLink {
                key: key.clone(),
                // SAFETY: running on the manager's queue.
                frame_size: AtomicUsize::new(unsafe { central.maximumUpdateValueLength() }),
                queue: self.ivars().queue.clone(),
                delegate: OnQueue(self.retain()),
                manager: OnQueue(manager.retain()),
            });
            state.centrals.insert(
                key.clone(),
                Central {
                    central: central.retain(),
                    link: Arc::clone(&link),
                    pending: None,
                    queue: VecDeque::new(),
                },
            );
            link
        };
        self.context().hub.connect(&key, link);
        self.context().report_advertising();
    }

    fn unsubscribed(&self, central: &CBCentral, characteristic: &CBCharacteristic) {
        if !is_uuid(characteristic, RESPONSE_UUID) {
            return;
        }
        let key = central_key(central);
        let removed = self.ivars().state.borrow_mut().centrals.remove(&key);
        self.context().hub.disconnect(&key);
        drop(removed);
        if !self.context().is_stopped() {
            self.context().report_advertising();
        }
    }

    fn write_requests(&self, manager: &CBPeripheralManager, requests: &NSArray<CBATTRequest>) {
        let Some(first) = requests.firstObject() else {
            return;
        };
        let respond = |result: CBATTError| {
            // SAFETY: running on the manager's queue; the first request of
            // the batch answers the whole batch, as CoreBluetooth requires.
            unsafe { manager.respondToRequest_withResult(&first, result) };
        };
        let mut frames = Vec::with_capacity(requests.count());
        // A batch is all or nothing.
        for request in requests.iter() {
            // SAFETY: running on the manager's queue.
            let (characteristic, offset, central, value) = unsafe {
                (
                    request.characteristic(),
                    request.offset(),
                    request.central(),
                    request.value(),
                )
            };
            if !is_uuid(&characteristic, REQUEST_UUID) {
                respond(CBATTError::WriteNotPermitted);
                return;
            }
            if offset != 0 {
                // Frames must fit one write; long writes are not supported.
                respond(CBATTError::InvalidOffset);
                return;
            }
            let key = central_key(&central);
            if !self.context().hub.contains(&key) {
                // Responses could not reach a central that has not
                // subscribed, so its requests are refused.
                respond(CBATTError::WriteNotPermitted);
                return;
            }
            // SAFETY: running on the manager's queue.
            let frame_size = unsafe { central.maximumUpdateValueLength() };
            frames.push((key, frame_size, value.map(|value| value.to_vec())));
        }
        {
            let state = self.ivars().state.borrow();
            for (key, frame_size, _) in &frames {
                if let Some(central) = state.centrals.get(key) {
                    central
                        .link
                        .frame_size
                        .store(*frame_size, Ordering::Relaxed);
                }
            }
        }
        for (key, _, frame) in frames {
            self.context().hub.deliver(&key, frame.unwrap_or_default());
        }
        respond(CBATTError::Success);
    }

    fn enqueue(&self, key: &str, frames: Frames) {
        if let Some(central) = self.ivars().state.borrow_mut().centrals.get_mut(key) {
            central.queue.push_back(frames);
        }
    }

    /// Sends queued frames until CoreBluetooth's transmit queue is full;
    /// `peripheralManagerIsReadyToUpdateSubscribers:` resumes.
    fn drain(&self, manager: &CBPeripheralManager) {
        loop {
            let next = {
                let mut state = self.ivars().state.borrow_mut();
                let Some(response) = state.response.clone() else {
                    return;
                };
                state.centrals.iter_mut().find_map(|(key, central)| {
                    central.next_frame().map(|frame| {
                        (
                            key.clone(),
                            central.central.clone(),
                            frame,
                            response.clone(),
                        )
                    })
                })
            };
            let Some((key, central, frame, response)) = next else {
                return;
            };
            let data = NSData::with_bytes(&frame);
            let targets = NSArray::from_retained_slice(&[central]);
            // SAFETY: running on the manager's queue; `frame` fits the
            // central's maximum update length, so nothing is truncated.
            let sent = unsafe {
                manager.updateValue_forCharacteristic_onSubscribedCentrals(
                    &data,
                    &response,
                    Some(&targets),
                )
            };
            if !sent {
                if let Some(central) = self.ivars().state.borrow_mut().centrals.get_mut(&key) {
                    central.pending = Some(frame);
                }
                return;
            }
        }
    }
}

/// Queues notifications for one central on the manager's queue.
struct MacLink {
    key: String,
    frame_size: AtomicUsize,
    queue: DispatchRetained<DispatchQueue>,
    delegate: OnQueue<Retained<Delegate>>,
    manager: OnQueue<Retained<CBPeripheralManager>>,
}

impl Link for MacLink {
    fn frame_size(&self) -> usize {
        self.frame_size.load(Ordering::Relaxed)
    }

    fn send(&self, frames: Frames) {
        let delegate = self.delegate.clone();
        let manager = self.manager.clone();
        let key = self.key.clone();
        self.queue.exec_async(move || {
            let (delegate, manager) = (delegate, manager);
            // Dropped there when the central unsubscribed in the meantime.
            delegate.0.enqueue(&key, frames);
            delegate.0.drain(&manager.0);
        });
    }
}

fn is_uuid(characteristic: &CBCharacteristic, uuid: &str) -> bool {
    // SAFETY: reading an immutable attribute property.
    let actual = unsafe { characteristic.UUID().UUIDString() };
    actual.to_string().eq_ignore_ascii_case(uuid)
}

fn central_key(central: &CBCentral) -> String {
    // SAFETY: reading an immutable peer property.
    unsafe { central.identifier() }.UUIDString().to_string()
}

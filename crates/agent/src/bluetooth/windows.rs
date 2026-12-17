//! Windows peripheral: `GattServiceProvider` (Windows 10 1803 or later).
//!
//! WinRT raises events on thread-pool threads. Handlers only forward them to
//! a dedicated input thread, which owns the peripheral's state and performs
//! the blocking WinRT calls; a second thread sends notifications so a slow
//! client never delays incoming writes.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ::windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristicProperties, GattCommunicationStatus, GattLocalCharacteristic,
    GattLocalCharacteristicParameters, GattProtectionLevel, GattProtocolError, GattServiceProvider,
    GattServiceProviderAdvertisementStatus, GattServiceProviderAdvertisementStatusChangedEventArgs,
    GattServiceProviderAdvertisingParameters, GattSubscribedClient, GattWriteOption,
    GattWriteRequestedEventArgs,
};
use ::windows::Devices::Bluetooth::{BluetoothAdapter, BluetoothError};
use ::windows::Foundation::{Deferral, TypedEventHandler};
use ::windows::Storage::Streams::{DataReader, DataWriter, IBuffer};
use ::windows::Win32::System::SystemInformation::{
    ComputerNamePhysicalDnsHostname, GetComputerNameExW,
};
use ::windows::core::{GUID, IInspectable, PWSTR, Ref};

use super::frame::{Frames, MIN_FRAME};
use super::session::{Hub, Link};
use super::{
    BluetoothStatus, Context, INFO_UUID, REQUEST_UUID, RESPONSE_UUID, SERVICE_UUID, info,
    unavailable, uuid_u128,
};
use crate::error::AgentError;

/// How long `start` waits for the advertisement to come up.
const START_TIMEOUT: Duration = Duration::from_secs(15);

const SERVICE: GUID = GUID::from_u128(uuid_u128(SERVICE_UUID));
const REQUEST: GUID = GUID::from_u128(uuid_u128(REQUEST_UUID));
const RESPONSE: GUID = GUID::from_u128(uuid_u128(RESPONSE_UUID));
const INFO: GUID = GUID::from_u128(uuid_u128(INFO_UUID));

/// Events for the input thread.
enum Input {
    Write(GattWriteRequestedEventArgs, Deferral),
    SubscribersChanged,
    Advertisement {
        status: GattServiceProviderAdvertisementStatus,
        error: BluetoothError,
    },
    Stop,
}

enum Output {
    Send(GattSubscribedClient, Frames),
    Stop,
}

/// A running peripheral; dropping it stops advertising and removes the
/// service.
pub(super) struct Peripheral {
    context: Arc<Context>,
    provider: GattServiceProvider,
    request: GattLocalCharacteristic,
    response: GattLocalCharacteristic,
    tokens: Tokens,
    input: Sender<Input>,
    output: Sender<Output>,
    threads: Vec<JoinHandle<()>>,
}

#[derive(Default)]
struct Tokens {
    write: Option<i64>,
    subscribers: Option<i64>,
    advertisement: Option<i64>,
}

impl Peripheral {
    pub(super) fn start(
        hub: Hub,
        _name: &str,
        on_status: Arc<dyn Fn(BluetoothStatus) + Send + Sync>,
    ) -> Result<Self, AgentError> {
        let adapter = BluetoothAdapter::GetDefaultAsync()
            .and_then(|operation| operation.join())
            .map_err(|_| unavailable("no Bluetooth adapter was found"))?;
        let peripheral_role = adapter.IsLowEnergySupported().unwrap_or(false)
            && adapter.IsPeripheralRoleSupported().unwrap_or(false);
        if !peripheral_role {
            return Err(unavailable(
                "this Bluetooth adapter cannot act as a Bluetooth LE peripheral",
            ));
        }

        let result = GattServiceProvider::CreateAsync(SERVICE)
            .and_then(|operation| operation.join())
            .map_err(|err| unavailable(format!("cannot create the Bluetooth service: {err}")))?;
        check(result.Error(), "cannot create the Bluetooth service")?;
        let provider = result
            .ServiceProvider()
            .map_err(|err| unavailable(format!("cannot create the Bluetooth service: {err}")))?;
        let service = provider
            .Service()
            .map_err(|err| unavailable(format!("cannot create the Bluetooth service: {err}")))?;

        let request = characteristic(&service, REQUEST, |parameters| {
            parameters.SetCharacteristicProperties(
                GattCharacteristicProperties::Write
                    | GattCharacteristicProperties::WriteWithoutResponse,
            )?;
            parameters.SetWriteProtectionLevel(GattProtectionLevel::EncryptionRequired)
        })?;
        // Responses only follow writes to `request`, which already require
        // an encrypted link.
        let response = characteristic(&service, RESPONSE, |parameters| {
            parameters.SetCharacteristicProperties(GattCharacteristicProperties::Notify)
        })?;
        characteristic(&service, INFO, |parameters| {
            parameters.SetCharacteristicProperties(GattCharacteristicProperties::Read)?;
            parameters.SetReadProtectionLevel(GattProtectionLevel::Plain)?;
            parameters.SetStaticValue(&to_buffer(&info())?)
        })?;

        // Windows advertises the computer's Bluetooth name; a custom local
        // name cannot be set.
        let context = Arc::new(Context::new(hub, computer_name(), on_status));
        let (input, inputs) = mpsc::channel();
        let (output, outputs) = mpsc::channel();
        let (startup, started) = mpsc::sync_channel(1);
        let mut peripheral = Self {
            context: Arc::clone(&context),
            provider,
            request,
            response,
            tokens: Tokens::default(),
            input,
            output,
            threads: Vec::new(),
        };

        let worker = InputWorker {
            context: Arc::clone(&context),
            response: peripheral.response.clone(),
            output: peripheral.output.clone(),
            startup: Some(startup),
            advertising: false,
        };
        peripheral.spawn("oneosx-bluetooth-input", move || worker.run(inputs))?;
        let response = peripheral.response.clone();
        let notifier_context = Arc::clone(&context);
        peripheral.spawn("oneosx-bluetooth-notify", move || {
            notify_loop(&notifier_context, &response, &outputs);
        })?;
        peripheral.subscribe_events()?;

        let parameters = GattServiceProviderAdvertisingParameters::new()
            .and_then(|parameters| {
                parameters.SetIsConnectable(true)?;
                parameters.SetIsDiscoverable(true)?;
                Ok(parameters)
            })
            .map_err(|err| unavailable(format!("cannot start advertising: {err}")))?;
        peripheral
            .provider
            .StartAdvertisingWithParameters(&parameters)
            .map_err(|err| unavailable(format!("cannot start advertising: {err}")))?;

        match started.recv_timeout(START_TIMEOUT) {
            Ok(Ok(())) => Ok(peripheral),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(unavailable(format!(
                "Bluetooth advertising did not start within {} s",
                START_TIMEOUT.as_secs()
            ))),
        }
    }

    fn spawn(
        &mut self,
        name: &str,
        work: impl FnOnce() + Send + 'static,
    ) -> Result<(), AgentError> {
        let handle = thread::Builder::new()
            .name(name.to_owned())
            .spawn(work)
            .map_err(|err| unavailable(format!("cannot start a Bluetooth thread: {err}")))?;
        self.threads.push(handle);
        Ok(())
    }

    /// Forwards WinRT events to the input thread.
    fn subscribe_events(&mut self) -> Result<(), AgentError> {
        let failed = |err: ::windows::core::Error| {
            unavailable(format!("cannot register for Bluetooth events: {err}"))
        };
        let input = self.input.clone();
        self.tokens.write = Some(
            self.request
                .WriteRequested(&TypedEventHandler::new(
                    move |_: Ref<GattLocalCharacteristic>,
                          args: Ref<GattWriteRequestedEventArgs>| {
                        let args = args.ok()?;
                        let deferral = args.GetDeferral()?;
                        let _ = input.send(Input::Write(args.clone(), deferral));
                        Ok(())
                    },
                ))
                .map_err(failed)?,
        );
        let input = self.input.clone();
        self.tokens.subscribers = Some(
            self.response
                .SubscribedClientsChanged(&TypedEventHandler::new(
                    move |_: Ref<GattLocalCharacteristic>, _: Ref<IInspectable>| {
                        let _ = input.send(Input::SubscribersChanged);
                        Ok(())
                    },
                ))
                .map_err(failed)?,
        );
        let input = self.input.clone();
        self.tokens.advertisement =
            Some(
                self.provider
                    .AdvertisementStatusChanged(
                        &TypedEventHandler::new(
                            move |_: Ref<GattServiceProvider>,
                                  args: Ref<
                                GattServiceProviderAdvertisementStatusChangedEventArgs,
                            >| {
                                let args = args.ok()?;
                                let _ = input.send(Input::Advertisement {
                                    status: args.Status()?,
                                    error: args.Error()?,
                                });
                                Ok(())
                            },
                        ),
                    )
                    .map_err(failed)?,
            );
        Ok(())
    }
}

impl Drop for Peripheral {
    fn drop(&mut self) {
        self.context.stop();
        if let Some(token) = self.tokens.write.take() {
            let _ = self.request.RemoveWriteRequested(token);
        }
        if let Some(token) = self.tokens.subscribers.take() {
            let _ = self.response.RemoveSubscribedClientsChanged(token);
        }
        if let Some(token) = self.tokens.advertisement.take() {
            let _ = self.provider.RemoveAdvertisementStatusChanged(token);
        }
        let _ = self.provider.StopAdvertising();
        let _ = self.input.send(Input::Stop);
        let _ = self.output.send(Output::Stop);
        let current = thread::current().id();
        for handle in self.threads.drain(..) {
            if handle.thread().id() != current {
                let _ = handle.join();
            }
        }
        // Releasing the provider removes the service.
    }
}

fn characteristic(
    service: &::windows::Devices::Bluetooth::GenericAttributeProfile::GattLocalService,
    uuid: GUID,
    configure: impl FnOnce(&GattLocalCharacteristicParameters) -> ::windows::core::Result<()>,
) -> Result<GattLocalCharacteristic, AgentError> {
    let failed = |err: ::windows::core::Error| {
        unavailable(format!("cannot create a Bluetooth characteristic: {err}"))
    };
    let parameters = GattLocalCharacteristicParameters::new().map_err(failed)?;
    configure(&parameters).map_err(failed)?;
    let result = service
        .CreateCharacteristicAsync(uuid, &parameters)
        .and_then(|operation| operation.join())
        .map_err(failed)?;
    check(result.Error(), "cannot create a Bluetooth characteristic")?;
    result.Characteristic().map_err(failed)
}

fn check(error: ::windows::core::Result<BluetoothError>, context: &str) -> Result<(), AgentError> {
    match error {
        Ok(BluetoothError::Success) => Ok(()),
        Ok(error) => Err(unavailable(format!("{context}: {}", describe(error)))),
        Err(err) => Err(unavailable(format!("{context}: {err}"))),
    }
}

fn describe(error: BluetoothError) -> String {
    match error {
        BluetoothError::RadioNotAvailable => "Bluetooth is turned off or unavailable".into(),
        BluetoothError::DisabledByUser => "Bluetooth is turned off".into(),
        BluetoothError::DisabledByPolicy => "Bluetooth is disabled by policy".into(),
        BluetoothError::NotSupported | BluetoothError::TransportNotSupported => {
            "this Bluetooth adapter cannot act as a Bluetooth LE peripheral".into()
        }
        BluetoothError::ResourceInUse => "Bluetooth is in use by another app".into(),
        BluetoothError::ConsentRequired => "Bluetooth access needs the user's consent".into(),
        other => format!("Bluetooth error {}", other.0),
    }
}

/// The state owned by the input thread.
struct InputWorker {
    context: Arc<Context>,
    response: GattLocalCharacteristic,
    output: Sender<Output>,
    /// Answers `Peripheral::start` once.
    startup: Option<SyncSender<Result<(), AgentError>>>,
    advertising: bool,
}

impl InputWorker {
    fn run(mut self, inputs: Receiver<Input>) {
        while let Ok(input) = inputs.recv() {
            match input {
                Input::Write(args, deferral) => {
                    if let Err(err) = self.write(&args) {
                        tracing::debug!(error = %err, "dropped a Bluetooth write");
                    }
                    let _ = deferral.Complete();
                }
                Input::SubscribersChanged => self.sync_subscribers(),
                Input::Advertisement { status, error } => self.advertisement(status, error),
                Input::Stop => break,
            }
        }
    }

    fn write(&mut self, args: &GattWriteRequestedEventArgs) -> ::windows::core::Result<()> {
        // Null when the client disconnected in the meantime.
        let request = args.GetRequestAsync()?.join()?;
        let key = args.Session()?.DeviceId()?.Id()?.to_string();
        let with_response = request.Option()? == GattWriteOption::WriteWithResponse;
        let refuse = |error: ::windows::core::Result<u8>| -> ::windows::core::Result<()> {
            if with_response {
                request.RespondWithProtocolError(error?)?;
            }
            Ok(())
        };
        if request.Offset()? != 0 {
            // Frames must fit one write; long writes are not supported.
            return refuse(GattProtocolError::InvalidOffset());
        }
        if !self.context.hub.contains(&key) {
            // The subscription event may still be on its way.
            self.sync_subscribers();
        }
        if !self.context.hub.contains(&key) {
            // Responses could not reach a client that has not subscribed,
            // so its requests are refused.
            return refuse(GattProtocolError::WriteNotPermitted());
        }
        let frame = from_buffer(&request.Value()?)?;
        self.context.hub.deliver(&key, frame);
        if with_response {
            request.Respond()?;
        }
        Ok(())
    }

    /// Mirrors the subscribed clients into the hub's sessions.
    fn sync_subscribers(&mut self) {
        if self.context.is_stopped() {
            return;
        }
        let mut current = HashMap::new();
        match self.response.SubscribedClients() {
            Ok(clients) => {
                for client in clients {
                    let key = client
                        .Session()
                        .and_then(|session| session.DeviceId())
                        .and_then(|device| device.Id());
                    if let Ok(key) = key {
                        current.insert(key.to_string(), client);
                    }
                }
            }
            Err(err) => tracing::warn!(error = %err, "cannot list Bluetooth subscribers"),
        }
        let hub = &self.context.hub;
        hub.retain(|key| current.contains_key(key));
        for (key, client) in current {
            if !hub.contains(&key) {
                let link = Arc::new(WinLink {
                    client,
                    output: self.output.clone(),
                });
                hub.connect(&key, link);
            }
        }
        if self.advertising {
            self.context.report_advertising();
        }
    }

    fn advertisement(
        &mut self,
        status: GattServiceProviderAdvertisementStatus,
        error: BluetoothError,
    ) {
        if self.context.is_stopped() {
            return;
        }
        if status == GattServiceProviderAdvertisementStatus::Started
            || status == GattServiceProviderAdvertisementStatus::StartedWithoutAllAdvertisementData
        {
            self.advertising = true;
            if let Some(startup) = self.startup.take() {
                let _ = startup.send(Ok(()));
            }
            self.context.report_advertising();
        } else if status == GattServiceProviderAdvertisementStatus::Aborted
            || status == GattServiceProviderAdvertisementStatus::Stopped
        {
            self.advertising = false;
            let message = if error == BluetoothError::Success {
                "Bluetooth advertising stopped".to_owned()
            } else {
                describe(error)
            };
            match self.startup.take() {
                Some(startup) => {
                    let _ = startup.send(Err(unavailable(message)));
                }
                None => self.context.report_unavailable(message),
            }
        }
    }
}

/// Sends queued responses, one notification at a time.
fn notify_loop(context: &Context, response: &GattLocalCharacteristic, outputs: &Receiver<Output>) {
    while let Ok(Output::Send(client, frames)) = outputs.recv() {
        for frame in frames {
            if context.is_stopped() {
                return;
            }
            let sent = to_buffer(&frame)
                .and_then(|buffer| response.NotifyValueForSubscribedClientAsync(&buffer, &client))
                .and_then(|operation| operation.join())
                .and_then(|result| result.Status());
            match sent {
                Ok(GattCommunicationStatus::Success) => {}
                Ok(status) => {
                    tracing::debug!(status = status.0, "a Bluetooth notification failed");
                    break;
                }
                Err(err) => {
                    tracing::debug!(error = %err, "a Bluetooth notification failed");
                    break;
                }
            }
        }
    }
}

struct WinLink {
    client: GattSubscribedClient,
    output: Sender<Output>,
}

impl Link for WinLink {
    fn frame_size(&self) -> usize {
        self.client
            .MaxNotificationSize()
            .map_or(MIN_FRAME, usize::from)
    }

    fn send(&self, frames: Frames) {
        let _ = self.output.send(Output::Send(self.client.clone(), frames));
    }
}

fn to_buffer(bytes: &[u8]) -> ::windows::core::Result<IBuffer> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(bytes)?;
    writer.DetachBuffer()
}

fn from_buffer(buffer: &IBuffer) -> ::windows::core::Result<Vec<u8>> {
    let reader = DataReader::FromBuffer(buffer)?;
    let len = usize::try_from(reader.UnconsumedBufferLength()?).unwrap_or(0);
    let mut bytes = vec![0; len];
    reader.ReadBytes(&mut bytes)?;
    Ok(bytes)
}

/// The computer's name, which Windows uses as its Bluetooth name.
fn computer_name() -> String {
    let mut len = 0u32;
    // SAFETY: a null buffer with length 0 asks for the required length.
    let _ = unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, None, &mut len) };
    let mut buffer = vec![0u16; len as usize + 1];
    len = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
    // SAFETY: `buffer` holds `len` UTF-16 units and outlives the call.
    let named = unsafe {
        GetComputerNameExW(
            ComputerNamePhysicalDnsHostname,
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut len,
        )
    };
    match named {
        Ok(()) => String::from_utf16_lossy(&buffer[..(len as usize).min(buffer.len())]),
        Err(_) => std::env::var("COMPUTERNAME").unwrap_or_default(),
    }
}

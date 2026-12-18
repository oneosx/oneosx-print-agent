//! BLE GATT printer transport for explicitly configured printers.
//!
//! This module runs inside the blocking per-printer queue worker. It does not
//! implement vendor Bluetooth protocols; it writes the same bytes a RAW TCP
//! printer would receive to the selected GATT characteristic. Bluetooth
//! Classic/SPP printers are intentionally unsupported.

use std::time::Duration;

use crate::error::{AgentError, ErrorCode};
use crate::printers::{BluetoothGattService, BluetoothPrinter};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const MIN_DISCOVERY: Duration = Duration::from_secs(1);
const MAX_DISCOVERY: Duration = Duration::from_secs(15);

fn bluetooth_error(code: ErrorCode) -> AgentError {
    AgentError::new(code, "Bluetooth printer operation failed")
}

fn runtime() -> Result<tokio::runtime::Runtime, AgentError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| bluetooth_error(ErrorCode::BluetoothUnavailable))
}

/// One-shot scan for named BLE peripherals. `duration` is clamped by callers
/// to 1..=15 seconds; nothing is remembered or persisted.
pub(crate) fn discover(duration: Duration) -> Result<Vec<BluetoothPrinter>, AgentError> {
    runtime()?.block_on(platform::discover(
        duration.clamp(MIN_DISCOVERY, MAX_DISCOVERY),
    ))
}

/// Connects to a selected BLE peripheral and lists its GATT services and
/// characteristics without writing to the printer.
pub(crate) fn gatt(device_id: &str) -> Result<Vec<BluetoothGattService>, AgentError> {
    runtime()?.block_on(platform::gatt(device_id))
}

/// Validates that the selected service and characteristic are reachable and
/// writable without sending printer data.
pub(crate) fn probe(
    device_id: &str,
    service_uuid: &str,
    characteristic_uuid: &str,
) -> Result<(), AgentError> {
    runtime()?.block_on(platform::operate(
        device_id,
        service_uuid,
        characteristic_uuid,
        None,
    ))
}

/// Sends the exact command bytes to the selected GATT characteristic.
pub(crate) fn send(
    device_id: &str,
    service_uuid: &str,
    characteristic_uuid: &str,
    bytes: &[u8],
) -> Result<(), AgentError> {
    runtime()?.block_on(platform::operate(
        device_id,
        service_uuid,
        characteristic_uuid,
        Some(bytes),
    ))
}

/// BLE GATT printer operations. Production uses [`BluetoothPrinterBackend`];
/// tests substitute a fake.
pub(crate) trait BluetoothPrinterClient: Send + Sync + 'static {
    fn discover(&self, duration: Duration) -> Result<Vec<BluetoothPrinter>, AgentError>;
    fn gatt(&self, device_id: &str) -> Result<Vec<BluetoothGattService>, AgentError>;
    fn probe(
        &self,
        device_id: &str,
        service_uuid: &str,
        characteristic_uuid: &str,
    ) -> Result<(), AgentError>;
    fn send(
        &self,
        device_id: &str,
        service_uuid: &str,
        characteristic_uuid: &str,
        bytes: &[u8],
    ) -> Result<(), AgentError>;
}

/// The real BLE GATT client of [`platform`].
pub(crate) struct BluetoothPrinterBackend;

impl BluetoothPrinterClient for BluetoothPrinterBackend {
    fn discover(&self, duration: Duration) -> Result<Vec<BluetoothPrinter>, AgentError> {
        discover(duration)
    }

    fn gatt(&self, device_id: &str) -> Result<Vec<BluetoothGattService>, AgentError> {
        gatt(device_id)
    }

    fn probe(
        &self,
        device_id: &str,
        service_uuid: &str,
        characteristic_uuid: &str,
    ) -> Result<(), AgentError> {
        probe(device_id, service_uuid, characteristic_uuid)
    }

    fn send(
        &self,
        device_id: &str,
        service_uuid: &str,
        characteristic_uuid: &str,
        bytes: &[u8],
    ) -> Result<(), AgentError> {
        send(device_id, service_uuid, characteristic_uuid, bytes)
    }
}

/// Data bytes per ATT write: the ATT handle and opcode use three bytes.
fn chunk_size(mtu: usize) -> usize {
    mtu.saturating_sub(3).max(1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WritePreference {
    WithoutResponse,
    WithResponse,
}

fn write_preference(without_response: bool, with_response: bool) -> Option<WritePreference> {
    if without_response {
        Some(WritePreference::WithoutResponse)
    } else if with_response {
        Some(WritePreference::WithResponse)
    } else {
        None
    }
}

fn normalize_uuid(uuid: &str) -> Option<String> {
    let compact: String = uuid.chars().filter(|c| *c != '-').collect();
    (compact.len() == 32 && compact.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| compact.to_ascii_lowercase())
}

#[cfg(any(target_os = "macos", windows))]
mod platform {
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    use btleplug::api::{
        Central, CharPropFlags, Manager as _, Peripheral as _, ScanFilter, WriteType,
    };
    use btleplug::platform::{Adapter, Manager, Peripheral};

    use super::{
        CONNECT_TIMEOUT, SEND_TIMEOUT, WritePreference, bluetooth_error, chunk_size,
        normalize_uuid, write_preference,
    };
    use crate::error::{AgentError, ErrorCode};
    use crate::printers::{BluetoothGattCharacteristic, BluetoothGattService, BluetoothPrinter};

    async fn adapters() -> Result<Vec<Adapter>, AgentError> {
        Manager::new()
            .await
            .map_err(|_| bluetooth_error(ErrorCode::BluetoothUnavailable))?
            .adapters()
            .await
            .map_err(|_| bluetooth_error(ErrorCode::BluetoothUnavailable))
    }

    pub(super) async fn discover(duration: Duration) -> Result<Vec<BluetoothPrinter>, AgentError> {
        let adapters = adapters().await?;
        let mut started = Vec::new();
        for adapter in adapters {
            if adapter.start_scan(ScanFilter::default()).await.is_ok() {
                started.push(adapter);
            }
        }
        if started.is_empty() {
            return Err(bluetooth_error(ErrorCode::BluetoothUnavailable));
        }
        tokio::time::sleep(duration).await;
        let mut found = BTreeMap::new();
        for adapter in &started {
            let peripherals = adapter
                .peripherals()
                .await
                .map_err(|_| bluetooth_error(ErrorCode::BluetoothUnavailable));
            let _ = adapter.stop_scan().await;
            for peripheral in peripherals? {
                let Some(properties) = peripheral
                    .properties()
                    .await
                    .map_err(|_| bluetooth_error(ErrorCode::BluetoothUnavailable))?
                else {
                    continue;
                };
                let Some(name) = properties.local_name.filter(|name| !name.trim().is_empty())
                else {
                    continue;
                };
                let device_id = peripheral.id().to_string();
                found
                    .entry(device_id.clone())
                    .or_insert(BluetoothPrinter { device_id, name });
            }
        }
        Ok(found.into_values().collect())
    }

    async fn peripheral(device_id: &str) -> Result<Peripheral, AgentError> {
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        for adapter in adapters().await? {
            if adapter.start_scan(ScanFilter::default()).await.is_err() {
                continue;
            }
            let mut found = None;
            loop {
                if let Some(peripheral) = adapter
                    .peripherals()
                    .await
                    .map_err(|_| bluetooth_error(ErrorCode::ConnectFailed))?
                    .into_iter()
                    .find(|peripheral| peripheral.id().to_string() == device_id)
                {
                    found = Some(peripheral);
                    break;
                }
                if Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let _ = adapter.stop_scan().await;
            if let Some(peripheral) = found {
                return Ok(peripheral);
            }
        }
        Err(bluetooth_error(ErrorCode::ConnectFailed))
    }

    async fn connect(peripheral: &Peripheral) -> Result<(), AgentError> {
        match tokio::time::timeout(CONNECT_TIMEOUT, peripheral.connect()).await {
            Ok(Ok(())) => Ok(()),
            _ => {
                let _ = peripheral.disconnect().await;
                Err(bluetooth_error(ErrorCode::ConnectFailed))
            }
        }
    }

    pub(super) async fn gatt(device_id: &str) -> Result<Vec<BluetoothGattService>, AgentError> {
        let peripheral = peripheral(device_id).await?;
        connect(&peripheral).await?;
        let result = tokio::time::timeout(SEND_TIMEOUT, async {
            peripheral
                .discover_services()
                .await
                .map_err(|_| bluetooth_error(ErrorCode::ConnectFailed))?;
            let mut services = BTreeMap::<String, Vec<BluetoothGattCharacteristic>>::new();
            for service in peripheral.services() {
                services.entry(service.uuid.to_string()).or_default();
            }
            for characteristic in peripheral.characteristics() {
                let write = characteristic
                    .properties
                    .intersects(CharPropFlags::WRITE | CharPropFlags::WRITE_WITHOUT_RESPONSE);
                services
                    .entry(characteristic.service_uuid.to_string())
                    .or_default()
                    .push(BluetoothGattCharacteristic {
                        uuid: characteristic.uuid.to_string(),
                        write,
                    });
            }
            Ok(services
                .into_iter()
                .map(|(uuid, characteristics)| BluetoothGattService {
                    uuid,
                    characteristics,
                })
                .collect())
        })
        .await
        .unwrap_or_else(|_| Err(bluetooth_error(ErrorCode::WriteFailed)));
        let disconnected = peripheral.disconnect().await;
        let value = result?;
        disconnected.map_err(|_| bluetooth_error(ErrorCode::WriteFailed))?;
        Ok(value)
    }

    pub(super) async fn operate(
        device_id: &str,
        service_uuid: &str,
        characteristic_uuid: &str,
        bytes: Option<&[u8]>,
    ) -> Result<(), AgentError> {
        let peripheral = peripheral(device_id).await?;
        connect(&peripheral).await?;
        let result = tokio::time::timeout(SEND_TIMEOUT, async {
            peripheral
                .discover_services()
                .await
                .map_err(|_| bluetooth_error(ErrorCode::ConnectFailed))?;
            let service_uuid = normalize_uuid(service_uuid)
                .ok_or_else(|| bluetooth_error(ErrorCode::WriteFailed))?;
            let characteristic_uuid = normalize_uuid(characteristic_uuid)
                .ok_or_else(|| bluetooth_error(ErrorCode::WriteFailed))?;
            let characteristic = peripheral
                .characteristics()
                .into_iter()
                .find(|characteristic| {
                    normalize_uuid(&characteristic.service_uuid.to_string()).as_deref()
                        == Some(service_uuid.as_str())
                        && normalize_uuid(&characteristic.uuid.to_string()).as_deref()
                            == Some(characteristic_uuid.as_str())
                })
                .ok_or_else(|| bluetooth_error(ErrorCode::WriteFailed))?;
            let write = match write_preference(
                characteristic
                    .properties
                    .contains(CharPropFlags::WRITE_WITHOUT_RESPONSE),
                characteristic.properties.contains(CharPropFlags::WRITE),
            )
            .ok_or_else(|| bluetooth_error(ErrorCode::WriteFailed))?
            {
                WritePreference::WithoutResponse => WriteType::WithoutResponse,
                WritePreference::WithResponse => WriteType::WithResponse,
            };
            if let Some(bytes) = bytes {
                for part in bytes.chunks(chunk_size(usize::from(peripheral.mtu()))) {
                    peripheral
                        .write(&characteristic, part, write)
                        .await
                        .map_err(|_| bluetooth_error(ErrorCode::WriteFailed))?;
                }
            }
            Ok(())
        })
        .await
        .unwrap_or_else(|_| Err(bluetooth_error(ErrorCode::WriteFailed)));
        let disconnected = peripheral.disconnect().await;
        result?;
        disconnected.map_err(|_| bluetooth_error(ErrorCode::WriteFailed))
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::collections::{BTreeMap, HashMap};
    use std::time::Duration;

    use zbus::zvariant::{Array, ObjectPath, OwnedObjectPath, OwnedValue, Value};
    use zbus::{Connection, Message};

    use super::{
        CONNECT_TIMEOUT, SEND_TIMEOUT, WritePreference, bluetooth_error, chunk_size,
        normalize_uuid, write_preference,
    };
    use crate::error::{AgentError, ErrorCode};
    use crate::printers::{BluetoothGattCharacteristic, BluetoothGattService, BluetoothPrinter};

    type Objects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;
    const BLUEZ: &str = "org.bluez";
    const DEVICE: &str = "org.bluez.Device1";
    const ADAPTER: &str = "org.bluez.Adapter1";
    const SERVICE: &str = "org.bluez.GattService1";
    const CHARACTERISTIC: &str = "org.bluez.GattCharacteristic1";
    const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";

    async fn call<B: serde::Serialize + zbus::zvariant::Type>(
        connection: &Connection,
        path: &ObjectPath<'_>,
        interface: &str,
        method: &str,
        body: &B,
    ) -> zbus::Result<Message> {
        connection
            .call_method(Some(BLUEZ), path, Some(interface), method, body)
            .await
    }

    fn string_property(properties: &HashMap<String, OwnedValue>, name: &str) -> Option<String> {
        String::try_from(properties.get(name)?.clone()).ok()
    }

    fn path_property(
        properties: &HashMap<String, OwnedValue>,
        name: &str,
    ) -> Option<OwnedObjectPath> {
        OwnedObjectPath::try_from(properties.get(name)?.clone()).ok()
    }

    fn string_array_property(properties: &HashMap<String, OwnedValue>, name: &str) -> Vec<String> {
        properties
            .get(name)
            .and_then(|value| Array::try_from(value.clone()).ok())
            .map(|array| {
                array
                    .inner()
                    .iter()
                    .filter_map(|value| <&str>::try_from(value).ok())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    async fn objects(connection: &Connection) -> Result<Objects, AgentError> {
        let root = ObjectPath::try_from("/")
            .map_err(|_| bluetooth_error(ErrorCode::BluetoothUnavailable))?;
        let reply = call(connection, &root, OBJECT_MANAGER, "GetManagedObjects", &())
            .await
            .map_err(|_| bluetooth_error(ErrorCode::BluetoothUnavailable))?;
        reply
            .body()
            .deserialize()
            .map_err(|_| bluetooth_error(ErrorCode::BluetoothUnavailable))
    }

    fn address_path(objects: &Objects, device_id: &str) -> Option<OwnedObjectPath> {
        objects.iter().find_map(|(path, interfaces)| {
            let properties = interfaces.get(DEVICE)?;
            let address = string_property(properties, "Address")?;
            address
                .eq_ignore_ascii_case(device_id)
                .then(|| path.clone())
        })
    }

    pub(super) async fn discover(duration: Duration) -> Result<Vec<BluetoothPrinter>, AgentError> {
        let connection = Connection::system()
            .await
            .map_err(|_| bluetooth_error(ErrorCode::BluetoothUnavailable))?;
        let initial = objects(&connection).await?;
        let adapters: Vec<_> = initial
            .iter()
            .filter_map(|(path, interfaces)| {
                let properties = interfaces.get(ADAPTER)?;
                let powered = bool::try_from(properties.get("Powered")?.clone()).unwrap_or(false);
                powered.then(|| path.clone())
            })
            .collect();
        if adapters.is_empty() {
            return Err(bluetooth_error(ErrorCode::BluetoothUnavailable));
        }
        let mut started = Vec::new();
        for adapter in adapters {
            match call(&connection, &adapter, ADAPTER, "StartDiscovery", &()).await {
                Ok(_) => started.push(adapter),
                Err(err) if err.to_string().contains("InProgress") => started.push(adapter),
                Err(_) => {}
            }
        }
        if started.is_empty() {
            return Err(bluetooth_error(ErrorCode::BluetoothUnavailable));
        }
        tokio::time::sleep(duration).await;
        let scan = objects(&connection).await;
        for adapter in &started {
            let _ = call(&connection, adapter, ADAPTER, "StopDiscovery", &()).await;
        }
        let scan = scan?;
        let mut found = BTreeMap::new();
        for interfaces in scan.values() {
            let Some(properties) = interfaces.get(DEVICE) else {
                continue;
            };
            let Some(name) =
                string_property(properties, "Name").filter(|name| !name.trim().is_empty())
            else {
                continue;
            };
            let Some(address) = string_property(properties, "Address") else {
                continue;
            };
            let device_id = address.to_ascii_uppercase();
            found
                .entry(device_id.clone())
                .or_insert(BluetoothPrinter { device_id, name });
        }
        Ok(found.into_values().collect())
    }

    async fn connect(connection: &Connection, device: &OwnedObjectPath) -> Result<(), AgentError> {
        match tokio::time::timeout(
            CONNECT_TIMEOUT,
            call(connection, device, DEVICE, "Connect", &()),
        )
        .await
        {
            Ok(Ok(_)) => Ok(()),
            _ => {
                let _ = call(connection, device, DEVICE, "Disconnect", &()).await;
                Err(bluetooth_error(ErrorCode::ConnectFailed))
            }
        }
    }

    async fn disconnect(connection: &Connection, device: &OwnedObjectPath) -> zbus::Result<()> {
        call(connection, device, DEVICE, "Disconnect", &())
            .await
            .map(|_| ())
    }

    pub(super) async fn gatt(device_id: &str) -> Result<Vec<BluetoothGattService>, AgentError> {
        let connection = Connection::system()
            .await
            .map_err(|_| bluetooth_error(ErrorCode::ConnectFailed))?;
        let objects_now = objects(&connection).await?;
        let device = address_path(&objects_now, device_id)
            .ok_or_else(|| bluetooth_error(ErrorCode::ConnectFailed))?;
        connect(&connection, &device).await?;
        let result = tokio::time::timeout(SEND_TIMEOUT, async {
            let objects_now = objects(&connection).await?;
            let mut services = BTreeMap::<String, Vec<BluetoothGattCharacteristic>>::new();
            for (path, interfaces) in &objects_now {
                let Some(properties) = interfaces.get(SERVICE) else {
                    continue;
                };
                if path_property(properties, "Device").as_ref() != Some(&device) {
                    continue;
                }
                let Some(uuid) = string_property(properties, "UUID") else {
                    continue;
                };
                services.entry(uuid).or_default();
                for characteristic_interfaces in objects_now.values() {
                    let Some(characteristic) = characteristic_interfaces.get(CHARACTERISTIC) else {
                        continue;
                    };
                    if path_property(characteristic, "Service").as_ref() != Some(path) {
                        continue;
                    }
                    let Some(characteristic_uuid) = string_property(characteristic, "UUID") else {
                        continue;
                    };
                    let flags = string_array_property(characteristic, "Flags");
                    let write = flags
                        .iter()
                        .any(|flag| flag == "write" || flag == "write-without-response");
                    services
                        .entry(string_property(properties, "UUID").unwrap_or_default())
                        .or_default()
                        .push(BluetoothGattCharacteristic {
                            uuid: characteristic_uuid,
                            write,
                        });
                }
            }
            Ok(services
                .into_iter()
                .map(|(uuid, characteristics)| BluetoothGattService {
                    uuid,
                    characteristics,
                })
                .collect())
        })
        .await
        .unwrap_or_else(|_| Err(bluetooth_error(ErrorCode::WriteFailed)));
        let disconnected = disconnect(&connection, &device).await;
        let value = result?;
        disconnected.map_err(|_| bluetooth_error(ErrorCode::WriteFailed))?;
        Ok(value)
    }

    pub(super) async fn operate(
        device_id: &str,
        service_uuid: &str,
        characteristic_uuid: &str,
        bytes: Option<&[u8]>,
    ) -> Result<(), AgentError> {
        let connection = Connection::system()
            .await
            .map_err(|_| bluetooth_error(ErrorCode::ConnectFailed))?;
        let objects_now = objects(&connection).await?;
        let device = address_path(&objects_now, device_id)
            .ok_or_else(|| bluetooth_error(ErrorCode::ConnectFailed))?;
        connect(&connection, &device).await?;
        let result = tokio::time::timeout(SEND_TIMEOUT, async {
            let objects_now = objects(&connection).await?;
            let service_uuid = normalize_uuid(service_uuid)
                .ok_or_else(|| bluetooth_error(ErrorCode::WriteFailed))?;
            let characteristic_uuid = normalize_uuid(characteristic_uuid)
                .ok_or_else(|| bluetooth_error(ErrorCode::WriteFailed))?;
            let selected = objects_now
                .iter()
                .find_map(|(path, interfaces)| {
                    let characteristic = interfaces.get(CHARACTERISTIC)?;
                    let service_path = path_property(characteristic, "Service")?;
                    let service_interfaces = objects_now.get(&service_path)?;
                    let service = service_interfaces.get(SERVICE)?;
                    let parent = path_property(service, "Device")?;
                    let service_id = string_property(service, "UUID")?;
                    let characteristic_id = string_property(characteristic, "UUID")?;
                    if parent != device
                        || normalize_uuid(&service_id).as_deref() != Some(service_uuid.as_str())
                        || normalize_uuid(&characteristic_id).as_deref()
                            != Some(characteristic_uuid.as_str())
                    {
                        return None;
                    }
                    let flags = string_array_property(characteristic, "Flags");
                    let preference = write_preference(
                        flags.iter().any(|flag| flag == "write-without-response"),
                        flags.iter().any(|flag| flag == "write"),
                    )?;
                    let mode = match preference {
                        WritePreference::WithoutResponse => "command",
                        WritePreference::WithResponse => "request",
                    };
                    Some((path.clone(), mode))
                })
                .ok_or_else(|| bluetooth_error(ErrorCode::WriteFailed))?;
            if let Some(bytes) = bytes {
                for part in bytes.chunks(chunk_size(23)) {
                    let options: HashMap<&str, Value<'_>> =
                        HashMap::from([("type", Value::from(selected.1))]);
                    let body = (part.to_vec(), options);
                    call(
                        &connection,
                        &selected.0,
                        CHARACTERISTIC,
                        "WriteValue",
                        &body,
                    )
                    .await
                    .map_err(|_| bluetooth_error(ErrorCode::WriteFailed))?;
                }
            }
            Ok(())
        })
        .await
        .unwrap_or_else(|_| Err(bluetooth_error(ErrorCode::WriteFailed)));
        let disconnected = disconnect(&connection, &device).await;
        result?;
        disconnected.map_err(|_| bluetooth_error(ErrorCode::WriteFailed))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{WritePreference, chunk_size, write_preference};

    #[test]
    fn chunks_leave_att_header_space() {
        assert_eq!(chunk_size(23), 20);
        assert_eq!(chunk_size(100), 97);
        assert_eq!(chunk_size(3), 1);
        assert_eq!(chunk_size(0), 1);
    }

    #[test]
    fn write_selection_requires_writable_property_and_prefers_command() {
        assert_eq!(write_preference(false, false), None);
        assert_eq!(
            write_preference(false, true),
            Some(WritePreference::WithResponse)
        );
        assert_eq!(
            write_preference(true, false),
            Some(WritePreference::WithoutResponse)
        );
        assert_eq!(
            write_preference(true, true),
            Some(WritePreference::WithoutResponse)
        );
    }
}

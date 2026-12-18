//! Printer registry: system printers reported by the OS plus user-configured
//! network printers (RAW TCP, IPP and printers of other computers' agents),
//! profiles, capabilities, the default printer and status.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::agent::{Inner, lock};
use crate::config::Config;
use crate::error::{AgentError, ErrorCode};
use crate::events::Event;
use crate::ids;
use crate::ipp::{self, IppPrinterInfo, IppTarget};
use crate::model::{
    Calibration, Capabilities, CommandLanguage, Media, Paper, PrinterProfile, PrinterState,
    PrinterStatus, StatusDetail,
};
use crate::net;
use crate::peer::{self, AgentTarget, PeerConfig};
use crate::system::{Document, DocumentSettings, SpoolerJob, SystemPrinter};

pub(crate) const DEFAULT_RAW_PORT: u16 = 9100;
pub(crate) const DEFAULT_IPP_PORT: u16 = 631;
pub(crate) const DEFAULT_IPP_PATH: &str = "/ipp/print";
/// Id of the single paper RAW printers report: the media in their profile.
pub(crate) const MEDIA_PAPER_ID: &str = "media";
/// Resolution assumed for IPP printers that do not report one.
const DEFAULT_IPP_DPI: u16 = 300;
pub(crate) const MAX_NAME_CHARS: usize = 64;
const MAX_PATH_CHARS: usize = 255;
const MEDIA_WIDTH_MM: RangeInclusive<f32> = 10.0..=300.0;
const MEDIA_HEIGHT_MM: RangeInclusive<f32> = 10.0..=2000.0;
const MEDIA_GAP_MM: RangeInclusive<f32> = 0.0..=20.0;
/// Calibration ranges, mirrored by the `Calibration` doc in `model.rs`.
const CALIBRATION_OFFSET_MM: RangeInclusive<f32> = -20.0..=20.0;
const CALIBRATION_SCALE_PERCENT: RangeInclusive<f32> = 90.0..=110.0;
const CALIBRATION_DARKNESS: RangeInclusive<u8> = 0..=15;
const CALIBRATION_SPEED: RangeInclusive<u8> = 1..=14;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrinterKind {
    System,
    Network,
}

/// How the agent talks to a network printer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkProtocol {
    /// RAW TCP (JetDirect, usually port 9100): bytes in the printer's
    /// command language. Documents are rasterized by the agent.
    #[default]
    Raw,
    /// IPP over HTTP (driverless printing, port 631).
    Ipp,
    /// IPP over HTTPS. The certificate seen when the printer was added is
    /// pinned; a different certificate fails with `tls_pin_mismatch`.
    Ipps,
    /// A printer of another computer's agent (`peer.rs`): jobs are
    /// forwarded unchanged and that agent renders, encodes and calibrates
    /// them. Added with `Agent::add_peer_printers` only.
    Agent,
    /// A user-configured BLE GATT printer. Bluetooth Classic/SPP is not supported.
    Bluetooth,
}

impl NetworkProtocol {
    pub fn default_port(self) -> u16 {
        match self {
            Self::Raw => DEFAULT_RAW_PORT,
            Self::Ipp | Self::Ipps => DEFAULT_IPP_PORT,
            Self::Agent => *crate::server::DEFAULT_PORTS.start(),
            Self::Bluetooth => 0,
        }
    }

    pub(crate) fn is_ipp(self) -> bool {
        matches!(self, Self::Ipp | Self::Ipps)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Printer {
    pub id: String,
    pub name: String,
    pub kind: PrinterKind,
    pub is_default: bool,
    pub status: PrinterStatus,
    pub profile: PrinterProfile,
    /// Network printers only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<NetworkProtocol>,
    /// `host:port` of network printers. Only exposed over IPC, never HTTP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Shared on the LAN as an AirPrint / Mopria printer (`share`). Only
    /// exposed over IPC, never HTTP; absent when false.
    #[serde(default, skip_serializing_if = "crate::share::is_false")]
    pub shared: bool,
}

/// A system printer the user hid from the agent. The OS keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HiddenPrinter {
    pub id: String,
    /// Display name as the OS reports it.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewNetworkPrinter {
    pub name: String,
    /// IP literal or DNS name, without port.
    pub host: String,
    /// Default: 9100 for `raw`, 631 for `ipp` and `ipps`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Default `raw`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<NetworkProtocol>,
    /// IPP resource path, default `/ipp/print`. Refused for `raw`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Default: TSPL, 203 dpi, GBK for `raw`; no command language, UTF-8
    /// and the printer's resolution for IPP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<PrinterProfile>,
}

/// A discovered BLE peripheral. `device_id` is an opaque platform identifier;
/// callers must pass it back unchanged and must not treat it as a network address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BluetoothPrinter {
    pub device_id: String,
    pub name: String,
}

/// A writable GATT characteristic offered by a selected BLE device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BluetoothGattCharacteristic {
    pub uuid: String,
    pub write: bool,
}

/// A GATT service and its characteristics on a selected BLE device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BluetoothGattService {
    pub uuid: String,
    pub characteristics: Vec<BluetoothGattCharacteristic>,
}

/// BLE GATT printer connection data, saved only after the user selects and validates it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BluetoothPrinterConfig {
    pub id: String,
    pub name: String,
    pub device_id: String,
    pub service_uuid: String,
    pub characteristic_uuid: String,
    #[serde(default)]
    pub profile: PrinterProfile,
}

impl BluetoothPrinterConfig {
    pub(crate) fn validate(&self) -> Result<(), AgentError> {
        if normalize_name(&self.name)? != self.name {
            return Err(invalid_config("Bluetooth printer name is not normalized"));
        }
        if self.id.len() != 15 || !self.id.starts_with("bt-") || !is_id_hex(&self.id[3..]) {
            return Err(invalid_config("Bluetooth printer id is invalid"));
        }
        if self.device_id.is_empty()
            || self.device_id.len() > 128
            || !self.device_id.is_ascii()
            || self.device_id.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err(invalid_config("Bluetooth device id is invalid"));
        }
        if normalize_gatt_uuid(&self.service_uuid).as_deref() != Some(self.service_uuid.as_str())
            || normalize_gatt_uuid(&self.characteristic_uuid).as_deref()
                != Some(self.characteristic_uuid.as_str())
        {
            return Err(invalid_config("Bluetooth GATT UUID is invalid"));
        }
        if normalize_profile(self.profile.clone())? != self.profile {
            return Err(invalid_config(
                "Bluetooth printer profile is not normalized",
            ));
        }
        Ok(())
    }
}

/// A user-created BLE GATT printer configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewBluetoothPrinter {
    pub name: String,
    pub device_id: String,
    pub service_uuid: String,
    pub characteristic_uuid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<PrinterProfile>,
}

fn normalize_device_id(device_id: &str) -> Result<String, AgentError> {
    let device_id = device_id.trim();
    if device_id.is_empty()
        || device_id.len() > 128
        || !device_id.is_ascii()
        || device_id.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(invalid_config("deviceId is invalid"));
    }
    Ok(device_id.to_owned())
}

fn normalize_gatt_uuid(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    let bytes = value.as_bytes();
    (bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, byte)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        }))
    .then_some(value)
}

pub(crate) fn is_bluetooth_printer_id(id: &str) -> bool {
    id.strip_prefix("bt-").is_some_and(is_id_hex)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrinterUpdate {
    /// Network printers only; system printer names come from the OS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<PrinterProfile>,
    /// Connection fields, network printers only. Giving any of them
    /// re-checks the printer: an IPP printer must answer, and an `ipps`
    /// printer's current certificate becomes the trusted one. A changed
    /// protocol without a port uses the protocol's default port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<NetworkProtocol>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl PrinterUpdate {
    fn changes_connection(&self) -> bool {
        self.host.is_some() || self.port.is_some() || self.protocol.is_some() || self.path.is_some()
    }
}

/// A network printer as persisted in the configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NetworkPrinterConfig {
    pub id: String,
    pub name: String,
    pub host: String,
    #[serde(default = "default_raw_port")]
    pub port: u16,
    #[serde(default)]
    pub protocol: NetworkProtocol,
    /// IPP resource path; IPP printers only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `ipps` only: lowercase hex SHA-256 of the trusted certificate (DER).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_pin: Option<String>,
    #[serde(default)]
    pub profile: PrinterProfile,
    /// `agent` only: the peer ([`PeerConfig::id`]); `host` and `port` are
    /// that peer's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    /// `agent` only: the printer id on the peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_printer: Option<String>,
}

fn default_raw_port() -> u16 {
    DEFAULT_RAW_PORT
}

impl NetworkPrinterConfig {
    /// Whether the entry is in the canonical form the agent writes.
    pub(crate) fn validate(&self) -> Result<(), AgentError> {
        if self.protocol == NetworkProtocol::Bluetooth {
            return Err(invalid_config(
                "Bluetooth printers have their own configuration entry",
            ));
        }
        let canonical = (
            normalize_name(&self.name)?,
            normalize_host(&self.host)?,
            validate_port(self.port)?,
            normalize_path(self.protocol, self.path.as_deref())?,
            normalize_profile(self.profile.clone())?,
        );
        if canonical
            != (
                self.name.clone(),
                self.host.clone(),
                self.port,
                self.path.clone(),
                self.profile.clone(),
            )
        {
            return Err(invalid_config("network printer entry is not normalized"));
        }
        let pin_valid = match self.protocol {
            NetworkProtocol::Ipps => self.tls_pin.as_deref().is_some_and(is_pin),
            NetworkProtocol::Raw
            | NetworkProtocol::Ipp
            | NetworkProtocol::Agent
            | NetworkProtocol::Bluetooth => self.tls_pin.is_none(),
        };
        if !pin_valid {
            return Err(invalid_config(
                "tlsPin must be a SHA-256 hex digest, for ipps printers only",
            ));
        }
        let agent_valid = match self.protocol {
            NetworkProtocol::Agent => {
                self.peer.is_some()
                    && self
                        .remote_printer
                        .as_deref()
                        .is_some_and(peer::is_remote_id)
            }
            NetworkProtocol::Raw
            | NetworkProtocol::Ipp
            | NetworkProtocol::Ipps
            | NetworkProtocol::Bluetooth => self.peer.is_none() && self.remote_printer.is_none(),
        };
        if !agent_valid {
            return Err(invalid_config(
                "peer and remotePrinter are required for agent printers, and only for them",
            ));
        }
        Ok(())
    }

    fn address(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// Same destination and trust: probe results for one apply to the other.
    fn same_connection(&self, other: &Self) -> bool {
        self.host == other.host
            && self.port == other.port
            && self.protocol == other.protocol
            && self.path == other.path
            && self.tls_pin == other.tls_pin
            && self.peer == other.peer
            && self.remote_printer == other.remote_printer
    }

    /// Where jobs for an agent printer go; `None` for other printers and
    /// when the peer is gone.
    fn agent_target(&self, peers: &[PeerConfig]) -> Option<AgentTarget> {
        let peer_id = self.peer.as_deref()?;
        let remote = self.remote_printer.as_deref()?;
        let peer = peers.iter().find(|p| p.id == peer_id)?;
        Some(AgentTarget::new(peer, remote))
    }

    fn ipp_target(&self) -> IppTarget {
        IppTarget {
            host: self.host.clone(),
            port: self.port,
            path: self
                .path
                .clone()
                .unwrap_or_else(|| DEFAULT_IPP_PATH.to_owned()),
            tls: self.protocol == NetworkProtocol::Ipps,
            pin: self.tls_pin.clone(),
            socket: None,
            user: None,
        }
    }

    fn target(&self, peers: &[PeerConfig]) -> Option<Target> {
        Some(match self.protocol {
            NetworkProtocol::Raw => Target::Raw {
                host: self.host.clone(),
                port: self.port,
                profile: self.profile.clone(),
            },
            NetworkProtocol::Ipp | NetworkProtocol::Ipps => Target::Ipp(self.ipp_target()),
            NetworkProtocol::Agent => Target::Agent(self.agent_target(peers)?),
            NetworkProtocol::Bluetooth => return None,
        })
    }
}

pub(crate) fn is_network_id(id: &str) -> bool {
    id.strip_prefix("net-").is_some_and(is_id_hex)
}

/// Whether `id` has the shape of [`ids::system_printer_id`].
pub(crate) fn is_system_id(id: &str) -> bool {
    id.strip_prefix("sys-").is_some_and(is_id_hex)
}

/// 12 lowercase hex chars: the random or hashed part of a printer id.
fn is_id_hex(hex: &str) -> bool {
    hex.len() == 12
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A lowercase hex SHA-256 digest.
fn is_pin(pin: &str) -> bool {
    pin.len() == 64
        && pin
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn invalid_config(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::InvalidPrinterConfig, message)
}

fn not_found(id: &str) -> AgentError {
    AgentError::new(
        ErrorCode::PrinterNotFound,
        format!("no printer with id {id:?}"),
    )
}

/// A printer name another agent reports, made acceptable here: control
/// characters dropped, at most [`MAX_NAME_CHARS`], `fallback` when empty.
pub(crate) fn display_name(name: &str, fallback: &str) -> String {
    let cleaned: String = name.chars().filter(|c| !c.is_control()).collect();
    let trimmed: String = cleaned.trim().chars().take(MAX_NAME_CHARS).collect();
    match normalize_name(&trimmed) {
        Ok(name) => name,
        Err(_) => fallback.chars().take(MAX_NAME_CHARS).collect(),
    }
}

/// The profile shown for an agent printer: the peer's, when valid here.
pub(crate) fn agent_profile(remote: Option<PrinterProfile>) -> PrinterProfile {
    remote
        .and_then(|profile| normalize_profile(profile).ok())
        .unwrap_or_else(peer::fallback_profile)
}

fn normalize_name(name: &str) -> Result<String, AgentError> {
    let name = name.trim();
    let chars = name.chars().count();
    if !(1..=MAX_NAME_CHARS).contains(&chars) {
        return Err(invalid_config(format!(
            "name must be 1..={MAX_NAME_CHARS} characters"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(invalid_config("name must not contain control characters"));
    }
    Ok(name.to_owned())
}

/// IP literal (IPv6 optionally bracketed) or DNS host name, lowercased.
pub(crate) fn normalize_host(host: &str) -> Result<String, AgentError> {
    let host = host.trim();
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if ip.is_unspecified() || ip.is_multicast() {
            return Err(invalid_config("host must be a unicast address"));
        }
        return Ok(ip.to_string());
    }
    let valid_label = |label: &str| {
        (1..=63).contains(&label.len())
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    if host.is_empty() || host.len() > 253 || !host.split('.').all(valid_label) {
        return Err(invalid_config(
            "host must be an IP address or a host name without scheme or port",
        ));
    }
    Ok(host.to_ascii_lowercase())
}

fn validate_port(port: u16) -> Result<u16, AgentError> {
    if port == 0 {
        return Err(invalid_config("port must be 1..=65535"));
    }
    Ok(port)
}

/// The IPP resource path for `protocol`: `None` for RAW printers (a
/// non-empty path is refused), else `path` with a leading `/` or the
/// default `/ipp/print`.
pub(crate) fn normalize_path(
    protocol: NetworkProtocol,
    path: Option<&str>,
) -> Result<Option<String>, AgentError> {
    let path = path.map(str::trim).filter(|path| !path.is_empty());
    if !protocol.is_ipp() {
        return match path {
            Some(_) => Err(invalid_config("path applies to IPP printers only")),
            None => Ok(None),
        };
    }
    let Some(path) = path else {
        return Ok(Some(DEFAULT_IPP_PATH.to_owned()));
    };
    let path = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    };
    // Visible ASCII only: the path goes into the request line unchanged.
    if path.len() > MAX_PATH_CHARS || !path.bytes().all(|b| b.is_ascii_graphic() && b != b'#') {
        return Err(invalid_config(format!(
            "path must be at most {MAX_PATH_CHARS} visible ASCII characters without '#'"
        )));
    }
    Ok(Some(path))
}

pub(crate) fn validate_profile(profile: &PrinterProfile) -> Result<(), AgentError> {
    if !(100..=600).contains(&profile.dpi) {
        return Err(invalid_config("profile.dpi must be 100..=600"));
    }
    match encoding_rs::Encoding::for_label(profile.encoding.as_bytes()) {
        // UTF-16 and "replacement" can only decode; text could not be sent.
        Some(encoding) if encoding.output_encoding() == encoding => {}
        _ => {
            return Err(invalid_config(format!(
                "profile.encoding {:?} is not a supported encoding label",
                profile.encoding
            )));
        }
    }
    if let Some(media) = &profile.media {
        validate_media(media)?;
    }
    validate_calibration(&profile.calibration)
}

fn validate_calibration(calibration: &Calibration) -> Result<(), AgentError> {
    let fields = [
        (
            "offsetXMm",
            calibration.offset_x_mm,
            &CALIBRATION_OFFSET_MM,
            "mm",
        ),
        (
            "offsetYMm",
            calibration.offset_y_mm,
            &CALIBRATION_OFFSET_MM,
            "mm",
        ),
        (
            "scaleXPercent",
            calibration.scale_x_percent,
            &CALIBRATION_SCALE_PERCENT,
            "%",
        ),
        (
            "scaleYPercent",
            calibration.scale_y_percent,
            &CALIBRATION_SCALE_PERCENT,
            "%",
        ),
    ];
    for (field, value, range, unit) in fields {
        if !value.is_finite() || !range.contains(&value) {
            return Err(invalid_config(format!(
                "profile.calibration.{field} must be {} to {} {unit} (got {value})",
                range.start(),
                range.end()
            )));
        }
    }
    if let Some(darkness) = calibration.darkness
        && !CALIBRATION_DARKNESS.contains(&darkness)
    {
        return Err(invalid_config(format!(
            "profile.calibration.darkness must be 0 to 15 (got {darkness})"
        )));
    }
    if let Some(speed) = calibration.speed
        && !CALIBRATION_SPEED.contains(&speed)
    {
        return Err(invalid_config(format!(
            "profile.calibration.speed must be 1 to 14 inches per second (got {speed})"
        )));
    }
    Ok(())
}

/// Rounds to 0.1; adding 0 turns -0.0 into 0.0, so a rounded-away offset
/// compares equal to the identity.
fn round_tenth(value: f32) -> f32 {
    ((f64::from(value) * 10.0).round() / 10.0) as f32 + 0.0
}

fn validate_media(media: &Media) -> Result<(), AgentError> {
    let within =
        |value: f32, range: &RangeInclusive<f32>| value.is_finite() && range.contains(&value);
    if !within(media.width_mm, &MEDIA_WIDTH_MM) {
        return Err(invalid_config("profile.media.widthMm must be 10..=300"));
    }
    if let Some(height) = media.height_mm
        && !within(height, &MEDIA_HEIGHT_MM)
    {
        return Err(invalid_config(
            "profile.media.heightMm must be 10..=2000 or absent for continuous rolls",
        ));
    }
    if !within(media.gap_mm, &MEDIA_GAP_MM) {
        return Err(invalid_config("profile.media.gapMm must be 0..=20"));
    }
    Ok(())
}

fn normalize_profile(mut profile: PrinterProfile) -> Result<PrinterProfile, AgentError> {
    profile.encoding = profile.encoding.trim().to_ascii_lowercase();
    if let Some(media) = &mut profile.media {
        // Rolls have no gap; adding 0 also turns -0.0 into 0.0.
        media.gap_mm = if media.height_mm.is_some() {
            media.gap_mm + 0.0
        } else {
            0.0
        };
    }
    validate_profile(&profile)?;
    let calibration = &mut profile.calibration;
    for value in [
        &mut calibration.offset_x_mm,
        &mut calibration.offset_y_mm,
        &mut calibration.scale_x_percent,
        &mut calibration.scale_y_percent,
    ] {
        *value = round_tenth(*value);
    }
    Ok(profile)
}

/// Profile of an IPP printer added without one: no command language (label
/// templates are refused), UTF-8 text, the printer's own resolution.
fn ipp_default_profile(info: &IppPrinterInfo) -> PrinterProfile {
    PrinterProfile {
        language: CommandLanguage::None,
        dpi: info
            .capabilities
            .dpi
            .filter(|dpi| (100..=600).contains(dpi))
            .unwrap_or(DEFAULT_IPP_DPI),
        encoding: "utf-8".to_owned(),
        media: None,
        calibration: Default::default(),
    }
}

/// The paper a RAW printer offers: its loaded media. Continuous rolls have
/// height 0 and match any requested length.
pub(crate) fn media_paper(media: &Media) -> Paper {
    match media.height_mm {
        Some(height_mm) => Paper {
            id: MEDIA_PAPER_ID.to_owned(),
            name: format!("{} x {} mm", media.width_mm, height_mm),
            width_mm: media.width_mm,
            height_mm,
        },
        None => Paper {
            id: MEDIA_PAPER_ID.to_owned(),
            name: format!("{} mm roll", media.width_mm),
            width_mm: media.width_mm,
            height_mm: 0.0,
        },
    }
}

/// RAW TCP printers accept documents once the profile names a command
/// language and the loaded media; the agent rasterizes for them.
pub(crate) fn raw_capabilities(profile: &PrinterProfile) -> Capabilities {
    let paper = profile.media.as_ref().map(media_paper);
    Capabilities {
        documents: profile.language != CommandLanguage::None && paper.is_some(),
        default_paper: paper.as_ref().map(|paper| paper.id.clone()),
        papers: paper.into_iter().collect(),
        custom_paper: false,
        trays: Vec::new(),
        duplex: false,
        color: false,
        dpi: Some(profile.dpi),
    }
}

/// Why a RAW printer cannot take a document job, with the most specific
/// code: no command language, or no media.
pub(crate) fn raw_document_error(profile: &PrinterProfile) -> Option<AgentError> {
    if profile.language == CommandLanguage::None {
        return Some(AgentError::new(
            ErrorCode::DocumentsNotSupported,
            "set the printer's command language to print documents",
        ));
    }
    if profile.media.is_none() {
        return Some(AgentError::new(
            ErrorCode::MediaRequired,
            "set the loaded label or roll size in the printer profile to print documents",
        ));
    }
    None
}

/// Status shown for an IPP printer whose probe failed.
fn ipp_failure_status(err: &AgentError) -> PrinterStatus {
    let (state, details) = match err.code {
        ErrorCode::ConnectFailed | ErrorCode::ConnectTimeout => {
            (PrinterState::Offline, vec![StatusDetail::Unreachable])
        }
        _ => (PrinterState::Error, Vec::new()),
    };
    PrinterStatus {
        state,
        details,
        spooler_jobs: None,
    }
}

/// Spooler states that make a system printer refuse jobs before they are
/// handed to the spooler, which would otherwise hold and print them later.
pub(crate) fn readiness_error(status: &PrinterStatus) -> Option<AgentError> {
    let (code, message) = match status.state {
        PrinterState::Offline => (ErrorCode::PrinterOffline, "the printer is offline"),
        PrinterState::Paused => (ErrorCode::PrinterPaused, "the printer is paused"),
        PrinterState::Error => (ErrorCode::PrinterError, "the printer reports an error"),
        PrinterState::Ready | PrinterState::Busy | PrinterState::Unknown => return None,
    };
    Some(AgentError::new(code, message))
}

/// IPP operations. Production uses [`crate::ipp`]; tests substitute a fake.
/// Every method blocks; call from a blocking thread.
pub(crate) trait IppClient: Send + Sync + 'static {
    fn probe(&self, target: &IppTarget) -> Result<IppPrinterInfo, AgentError>;

    fn print_document(
        &self,
        target: &IppTarget,
        document_name: &str,
        document: &Document,
        settings: &DocumentSettings,
    ) -> Result<(u32, Option<u32>), AgentError>;

    fn print_raw(
        &self,
        target: &IppTarget,
        document_name: &str,
        data: &[u8],
    ) -> Result<u32, AgentError>;

    fn job_state(&self, target: &IppTarget, job_id: u32) -> Result<SpoolerJob, AgentError>;
}

/// The IPP client of [`crate::ipp`].
pub(crate) struct Ipp;

impl IppClient for Ipp {
    fn probe(&self, target: &IppTarget) -> Result<IppPrinterInfo, AgentError> {
        ipp::probe(target)
    }

    fn print_document(
        &self,
        target: &IppTarget,
        document_name: &str,
        document: &Document,
        settings: &DocumentSettings,
    ) -> Result<(u32, Option<u32>), AgentError> {
        ipp::print_document(target, document_name, document, settings)
    }

    fn print_raw(
        &self,
        target: &IppTarget,
        document_name: &str,
        data: &[u8],
    ) -> Result<u32, AgentError> {
        ipp::print_raw(target, document_name, data)
    }

    fn job_state(&self, target: &IppTarget, job_id: u32) -> Result<SpoolerJob, AgentError> {
        ipp::job_state(target, job_id)
    }
}

#[derive(Debug, Clone)]
struct SystemEntry {
    id: String,
    /// Queue name: what the backend is called with.
    name: String,
    /// Shown as `Printer::name`.
    display_name: String,
    is_default: bool,
    status: PrinterStatus,
}

/// Volatile printer state: the last system printer listing, network probe
/// results and the last list announced in a `printers` event.
#[derive(Debug, Default)]
pub(crate) struct PrinterCache {
    system: Vec<SystemEntry>,
    /// Capabilities per system printer id, refreshed with the printer list.
    capabilities: HashMap<String, Capabilities>,
    network_status: HashMap<String, PrinterStatus>,
    /// Capabilities of IPP and agent printers from their last successful
    /// probe.
    ipp_capabilities: HashMap<String, Capabilities>,
    published: Option<Vec<Printer>>,
    listing_failed: bool,
}

impl PrinterCache {
    fn forget_network(&mut self, id: &str) {
        self.network_status.remove(id);
        self.ipp_capabilities.remove(id);
    }
}

/// Where a job's bytes go.
#[derive(Debug, Clone)]
pub(crate) enum Target {
    System {
        name: String,
    },
    /// RAW TCP; `profile` drives rasterization of documents.
    Raw {
        host: String,
        port: u16,
        profile: PrinterProfile,
    },
    Ipp(IppTarget),
    /// Another computer's agent: the job is forwarded unchanged.
    Agent(AgentTarget),
    /// A BLE GATT printer; `profile` drives rasterization of documents.
    Bluetooth {
        device_id: String,
        service_uuid: String,
        characteristic_uuid: String,
        profile: PrinterProfile,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedPrinter {
    pub id: String,
    pub name: String,
    pub profile: PrinterProfile,
    /// Network printers only.
    pub protocol: Option<NetworkProtocol>,
}

/// The printers the agent offers: hidden system printers are left out, and
/// a hidden OS default leaves no default rather than another printer.
fn compose(config: &Config, cache: &PrinterCache) -> Vec<Printer> {
    let visible = |p: &&SystemEntry| !config.hidden_printers.contains(&p.id);
    let exists = |id: &str| {
        cache.system.iter().filter(visible).any(|p| p.id == id)
            || config.network_printers.iter().any(|p| p.id == id)
            || config.bluetooth_printers.iter().any(|p| p.id == id)
    };
    let default_id = config
        .default_printer
        .as_deref()
        .filter(|id| exists(id))
        .or_else(|| {
            cache
                .system
                .iter()
                .find(|p| p.is_default)
                .filter(visible)
                .map(|p| p.id.as_str())
        });
    let system = cache.system.iter().filter(visible).map(|p| Printer {
        id: p.id.clone(),
        name: p.display_name.clone(),
        kind: PrinterKind::System,
        is_default: default_id == Some(p.id.as_str()),
        status: p.status.clone(),
        profile: config.profiles.get(&p.id).cloned().unwrap_or_default(),
        protocol: None,
        address: None,
        shared: config.shared_printers.contains(&p.id),
    });
    let network = config.network_printers.iter().map(|p| Printer {
        id: p.id.clone(),
        name: p.name.clone(),
        kind: PrinterKind::Network,
        is_default: default_id == Some(p.id.as_str()),
        status: cache
            .network_status
            .get(&p.id)
            .cloned()
            .unwrap_or_else(PrinterStatus::unknown),
        profile: p.profile.clone(),
        protocol: Some(p.protocol),
        address: Some(p.address()),
        shared: config.shared_printers.contains(&p.id),
    });
    let bluetooth = config.bluetooth_printers.iter().map(|p| Printer {
        id: p.id.clone(),
        name: p.name.clone(),
        kind: PrinterKind::Network,
        is_default: default_id == Some(p.id.as_str()),
        status: cache
            .network_status
            .get(&p.id)
            .cloned()
            .unwrap_or_else(PrinterStatus::unknown),
        profile: p.profile.clone(),
        protocol: Some(NetworkProtocol::Bluetooth),
        address: Some(p.device_id.clone()),
        shared: config.shared_printers.contains(&p.id),
    });
    system.chain(network).chain(bluetooth).collect()
}

/// The HTTP view of printers: never reveals network addresses.
pub(crate) fn without_addresses(mut printers: Vec<Printer>) -> Vec<Printer> {
    for printer in &mut printers {
        printer.address = None;
        printer.shared = false;
    }
    printers
}

/// Checks one network printer: a TCP connect for RAW, `Get-Printer-
/// Attributes` for IPP (which also yields capabilities), the peer's printer
/// list and capabilities for agent printers (which also yield the profile).
/// Blocking.
fn probe_network(
    ipp: &dyn IppClient,
    printer: &NetworkPrinterConfig,
    peers: &[PeerConfig],
) -> (PrinterStatus, Option<Capabilities>, Option<PrinterProfile>) {
    match printer.protocol {
        NetworkProtocol::Raw => return (net::probe(&printer.host, printer.port), None, None),
        NetworkProtocol::Bluetooth => return (PrinterStatus::unknown(), None, None),
        NetworkProtocol::Agent => {
            return match printer.agent_target(peers) {
                Some(target) => {
                    let probe = peer::probe(&target);
                    (probe.status, probe.capabilities, probe.profile)
                }
                None => (PrinterStatus::unknown(), None, None),
            };
        }
        NetworkProtocol::Ipp | NetworkProtocol::Ipps => {}
    }
    match ipp.probe(&printer.ipp_target()) {
        Ok(info) => (info.status, Some(info.capabilities), None),
        Err(err) => {
            tracing::debug!(
                printer = %printer.id,
                code = ?err.code,
                error = %err.message,
                "IPP printer probe failed"
            );
            (ipp_failure_status(&err), None, None)
        }
    }
}

impl Inner {
    /// All printers, network addresses included.
    pub(crate) fn printer_list(&self) -> Vec<Printer> {
        let config = lock(&self.config);
        let cache = lock(&self.printers);
        compose(&config, &cache)
    }

    /// `printer` or else the default printer. Errors: `printer_not_found`.
    pub(crate) fn resolve_printer(&self, id: Option<&str>) -> Result<ResolvedPrinter, AgentError> {
        let printers = self.printer_list();
        let printer = match id {
            Some(id) => printers
                .into_iter()
                .find(|p| p.id == id)
                .ok_or_else(|| not_found(id))?,
            None => printers.into_iter().find(|p| p.is_default).ok_or_else(|| {
                AgentError::new(
                    ErrorCode::PrinterNotFound,
                    "no printer given and no default printer is set",
                )
            })?,
        };
        Ok(ResolvedPrinter {
            id: printer.id,
            name: printer.name,
            profile: printer.profile,
            protocol: printer.protocol,
        })
    }

    /// The current destination of a printer, looked up when a job is sent
    /// so address and profile changes apply to queued jobs. `None` once the
    /// printer was removed or hidden: jobs still queued for it fail.
    pub(crate) fn printer_target(&self, id: &str) -> Option<Target> {
        let config = lock(&self.config);
        if is_network_id(id) {
            config
                .network_printers
                .iter()
                .find(|p| p.id == id)
                .and_then(|p| p.target(&config.peers))
        } else if is_bluetooth_printer_id(id) {
            config
                .bluetooth_printers
                .iter()
                .find(|p| p.id == id)
                .map(|p| Target::Bluetooth {
                    device_id: p.device_id.clone(),
                    service_uuid: p.service_uuid.clone(),
                    characteristic_uuid: p.characteristic_uuid.clone(),
                    profile: p.profile.clone(),
                })
        } else if config.hidden_printers.contains(id) {
            None
        } else {
            let cache = lock(&self.printers);
            cache
                .system
                .iter()
                .find(|p| p.id == id)
                .map(|p| Target::System {
                    name: p.name.clone(),
                })
        }
    }

    /// Emits a `printers` event even when the visible list is unchanged:
    /// hiding and restoring also change the hidden list UIs show.
    fn announce_printers(&self) {
        lock(&self.printers).published = None;
        self.publish_printers();
    }

    /// Emits a `printers` event when the list differs from the last one
    /// announced.
    pub(crate) fn publish_printers(&self) {
        let config = lock(&self.config);
        let mut cache = lock(&self.printers);
        let current = compose(&config, &cache);
        if cache.published.as_ref() != Some(&current) {
            cache.published = Some(current.clone());
            // Sent under the lock so concurrent publishers cannot reorder.
            self.emit(Event::Printers { printers: current });
        }
    }

    fn set_system_printers(
        &self,
        listed: Vec<SystemPrinter>,
        capabilities: HashMap<String, Capabilities>,
    ) {
        let mut seen = HashSet::new();
        let entries = listed
            .into_iter()
            .filter_map(|p| {
                let id = ids::system_printer_id(&p.name);
                seen.insert(id.clone()).then_some(SystemEntry {
                    id,
                    name: p.name,
                    display_name: p.display_name,
                    is_default: p.is_default,
                    status: p.status,
                })
            })
            .collect();
        let mut cache = lock(&self.printers);
        cache.system = entries;
        cache.capabilities = capabilities;
        cache.listing_failed = false;
    }

    /// Re-reads the system printers and their capabilities on a blocking
    /// thread.
    pub(crate) async fn refresh_system(&self) {
        let system = Arc::clone(&self.system);
        let result = tokio::task::spawn_blocking(move || {
            let listed = system.list()?;
            let capabilities = listed
                .iter()
                .filter_map(|printer| {
                    let id = ids::system_printer_id(&printer.name);
                    system
                        .capabilities(&printer.name)
                        .ok()
                        .map(|capabilities| (id, capabilities))
                })
                .collect();
            Ok::<_, AgentError>((listed, capabilities))
        })
        .await;
        match result {
            Ok(Ok((listed, capabilities))) => self.set_system_printers(listed, capabilities),
            Ok(Err(err)) => {
                let mut cache = lock(&self.printers);
                if !cache.listing_failed {
                    tracing::warn!(error = %err, "cannot list system printers");
                }
                cache.listing_failed = true;
            }
            Err(err) => tracing::error!(error = %err, "system printer listing panicked"),
        }
        self.publish_printers();
    }

    /// Document capabilities of a printer. System printer capabilities come
    /// from the cache maintained with the printer list (a cache miss asks the
    /// backend once); RAW printers derive them from the profile; IPP and
    /// agent printers report those of their last successful probe (every
    /// 30 s).
    ///
    /// Errors: `printer_not_found`, `printer_offline` for an IPP or agent
    /// printer not reached since the agent started, or whatever the backend
    /// reports.
    pub(crate) fn capabilities(&self, id: &str) -> Result<Capabilities, AgentError> {
        let printer = self.find_printer(id)?;
        match (printer.kind, printer.protocol) {
            (
                PrinterKind::Network,
                Some(NetworkProtocol::Ipp | NetworkProtocol::Ipps | NetworkProtocol::Agent),
            ) => lock(&self.printers)
                .ipp_capabilities
                .get(id)
                .cloned()
                .ok_or_else(|| {
                    AgentError::new(
                        ErrorCode::PrinterOffline,
                        "the printer has not answered yet; try again in a moment",
                    )
                }),
            (PrinterKind::Network, _) => Ok(raw_capabilities(&printer.profile)),
            (PrinterKind::System, _) => {
                if let Some(capabilities) = lock(&self.printers).capabilities.get(id).cloned() {
                    return Ok(capabilities);
                }
                let queue = lock(&self.printers)
                    .system
                    .iter()
                    .find(|p| p.id == id)
                    .map(|p| p.name.clone())
                    .ok_or_else(|| not_found(id))?;
                let capabilities = self.system.capabilities(&queue)?;
                lock(&self.printers)
                    .capabilities
                    .insert(id.to_owned(), capabilities.clone());
                Ok(capabilities)
            }
        }
    }

    /// Probes every network printer concurrently on blocking threads.
    pub(crate) async fn refresh_network(&self) {
        let (targets, peers): (Vec<NetworkPrinterConfig>, Arc<[PeerConfig]>) = {
            let config = lock(&self.config);
            (
                config.network_printers.clone(),
                Arc::from(config.peers.as_slice()),
            )
        };
        let probes: Vec<_> = targets
            .into_iter()
            .map(|printer| {
                let ipp = Arc::clone(&self.ipp);
                let peers = Arc::clone(&peers);
                let probed = printer.clone();
                (
                    printer,
                    tokio::task::spawn_blocking(move || probe_network(&*ipp, &probed, &peers)),
                )
            })
            .collect();
        let mut results = Vec::with_capacity(probes.len());
        for (printer, probe) in probes {
            let (status, capabilities, profile) = probe
                .await
                .unwrap_or_else(|_| (PrinterStatus::unknown(), None, None));
            results.push((printer, status, capabilities, profile));
        }
        // Agent printers show the profile their peer reports.
        let profiles: Vec<(String, PrinterProfile)> = results
            .iter()
            .filter_map(|(printer, _, _, profile)| {
                let profile = agent_profile(Some(profile.clone()?));
                (profile != printer.profile).then(|| (printer.id.clone(), profile))
            })
            .collect();
        if !profiles.is_empty() {
            let saved = self.update_config(|config| {
                for (id, profile) in profiles {
                    if let Some(printer) = config
                        .network_printers
                        .iter_mut()
                        .find(|p| p.id == id && p.protocol == NetworkProtocol::Agent)
                    {
                        printer.profile = profile;
                    }
                }
                Ok(())
            });
            if let Err(err) = saved {
                tracing::warn!(error = %err, "cannot save the profiles of agent printers");
            }
        }
        {
            let config = lock(&self.config);
            let mut cache = lock(&self.printers);
            for (probed, status, capabilities, _) in results {
                // Ignore results for printers removed or re-addressed meanwhile.
                let current = config
                    .network_printers
                    .iter()
                    .any(|p| p.id == probed.id && p.same_connection(&probed));
                if !current {
                    continue;
                }
                if let Some(capabilities) = capabilities {
                    cache
                        .ipp_capabilities
                        .insert(probed.id.clone(), capabilities);
                }
                cache.network_status.insert(probed.id, status);
            }
            let known = |id: &String| config.network_printers.iter().any(|p| &p.id == id);
            cache.network_status.retain(|id, _| known(id));
            cache.ipp_capabilities.retain(|id, _| known(id));
        }
        self.publish_printers();
    }

    pub(crate) fn probe_soon(self: &Arc<Self>) {
        let inner = Arc::clone(self);
        self.runtime
            .spawn(async move { inner.refresh_network().await });
    }

    fn find_printer(&self, id: &str) -> Result<Printer, AgentError> {
        self.printer_list()
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| not_found(id))
    }

    /// Contacts an IPP printer at its (new) connection and trusts its
    /// current certificate (`ipps`). RAW printers are not contacted here.
    /// Blocking.
    fn check_connection(
        &self,
        printer: &mut NetworkPrinterConfig,
    ) -> Result<Option<IppPrinterInfo>, AgentError> {
        printer.tls_pin = None;
        if !printer.protocol.is_ipp() {
            return Ok(None);
        }
        let info = self.ipp.probe(&printer.ipp_target())?;
        if printer.protocol == NetworkProtocol::Ipps {
            let pin = info.pin.clone().filter(|pin| is_pin(pin)).ok_or_else(|| {
                AgentError::new(
                    ErrorCode::Internal,
                    "the printer did not present a usable TLS certificate",
                )
            })?;
            printer.tls_pin = Some(pin);
        }
        Ok(Some(info))
    }

    /// Caches what the peer reported while an agent printer was added.
    pub(crate) fn remember_agent_probe(
        &self,
        id: &str,
        status: PrinterStatus,
        capabilities: Option<Capabilities>,
    ) {
        let mut cache = lock(&self.printers);
        cache.network_status.insert(id.to_owned(), status);
        if let Some(capabilities) = capabilities {
            cache.ipp_capabilities.insert(id.to_owned(), capabilities);
        }
    }

    /// Caches the probe made while adding or re-addressing a printer.
    fn remember_probe(&self, id: &str, info: &IppPrinterInfo) {
        let mut cache = lock(&self.printers);
        cache
            .network_status
            .insert(id.to_owned(), info.status.clone());
        cache
            .ipp_capabilities
            .insert(id.to_owned(), info.capabilities.clone());
    }

    /// Adds a network printer. IPP printers must answer a probe first; for
    /// `ipps` the certificate seen now is pinned. Blocking (network I/O);
    /// call from a blocking thread.
    pub(crate) fn add_network_printer(
        self: &Arc<Self>,
        new: NewNetworkPrinter,
    ) -> Result<Printer, AgentError> {
        let protocol = new.protocol.unwrap_or_default();
        if protocol == NetworkProtocol::Agent {
            return Err(invalid_config(
                "printers of another computer are added by connecting to it",
            ));
        }
        if protocol == NetworkProtocol::Bluetooth {
            return Err(invalid_config(
                "Bluetooth printers are added with add_bluetooth_printer",
            ));
        }
        let mut printer = NetworkPrinterConfig {
            id: String::new(),
            name: normalize_name(&new.name)?,
            host: normalize_host(&new.host)?,
            port: validate_port(new.port.unwrap_or(protocol.default_port()))?,
            protocol,
            path: normalize_path(protocol, new.path.as_deref())?,
            tls_pin: None,
            profile: PrinterProfile::default(),
            peer: None,
            remote_printer: None,
        };
        let profile = new.profile.map(normalize_profile).transpose()?;
        let probed = self.check_connection(&mut printer)?;
        printer.profile = match (profile, &probed) {
            (Some(profile), _) => profile,
            (None, Some(info)) => ipp_default_profile(info),
            (None, None) => PrinterProfile::default(),
        };
        printer.id = ids::network_printer_id()?;
        let id = printer.id.clone();
        self.update_config(|config| {
            config.network_printers.push(printer);
            Ok(())
        })?;
        tracing::info!(printer = %id, ?protocol, "network printer added");
        match &probed {
            Some(info) => self.remember_probe(&id, info),
            None => self.probe_soon(),
        }
        self.publish_printers();
        self.find_printer(&id)
    }

    /// One-shot BLE scan. Never adds anything. Bounded to 1..=15 seconds.
    pub(crate) fn discover_bluetooth_printers(
        &self,
        duration: Duration,
    ) -> Result<Vec<BluetoothPrinter>, AgentError> {
        if !(1..=15).contains(&duration.as_secs()) || duration.subsec_nanos() != 0 {
            return Err(AgentError::new(
                ErrorCode::BadRequest,
                "discovery takes 1 to 15 seconds",
            ));
        }
        self.ble.discover(duration)
    }

    /// Connects to a selected BLE device and lists its GATT services and
    /// characteristics. Blocking; call from a blocking thread.
    pub(crate) fn bluetooth_gatt(
        &self,
        device_id: &str,
    ) -> Result<Vec<BluetoothGattService>, AgentError> {
        let device_id = normalize_device_id(device_id)?;
        self.ble.gatt(&device_id)
    }

    /// Probes and saves a selected BLE GATT printer. The connection is
    /// validated before anything is persisted. Blocking; call from a blocking
    /// thread.
    pub(crate) fn add_bluetooth_printer(
        self: &Arc<Self>,
        new: NewBluetoothPrinter,
    ) -> Result<Printer, AgentError> {
        let name = normalize_name(&new.name)?;
        let device_id = normalize_device_id(&new.device_id)?;
        let service_uuid = normalize_gatt_uuid(&new.service_uuid)
            .ok_or_else(|| invalid_config("serviceUuid must be a 36-character UUID"))?;
        let characteristic_uuid = normalize_gatt_uuid(&new.characteristic_uuid)
            .ok_or_else(|| invalid_config("characteristicUuid must be a 36-character UUID"))?;
        let profile = normalize_profile(new.profile.unwrap_or_default())?;
        if lock(&self.config).bluetooth_printers.iter().any(|p| {
            p.device_id == device_id
                && p.service_uuid == service_uuid
                && p.characteristic_uuid == characteristic_uuid
        }) {
            return Err(invalid_config(
                "this Bluetooth printer has already been added",
            ));
        }
        self.ble
            .probe(&device_id, &service_uuid, &characteristic_uuid)?;
        let id = ids::bluetooth_printer_id()?;
        let printer = BluetoothPrinterConfig {
            id: id.clone(),
            name,
            device_id,
            service_uuid,
            characteristic_uuid,
            profile,
        };
        printer.validate()?;
        self.update_config(|config| {
            config.bluetooth_printers.push(printer);
            Ok(())
        })?;
        lock(&self.printers).network_status.insert(
            id.clone(),
            PrinterStatus {
                state: PrinterState::Ready,
                details: Vec::new(),
                spooler_jobs: None,
            },
        );
        tracing::info!(printer = %id, "Bluetooth printer added");
        self.publish_printers();
        self.find_printer(&id)
    }

    /// Renames a Bluetooth printer or changes its profile. Connection fields
    /// are changed only by removing and adding it again.
    fn update_bluetooth_printer(
        &self,
        id: &str,
        update: PrinterUpdate,
    ) -> Result<Printer, AgentError> {
        if update.host.is_some()
            || update.port.is_some()
            || update.protocol.is_some()
            || update.path.is_some()
        {
            return Err(invalid_config(
                "the connection of a Bluetooth printer is changed by removing and adding it",
            ));
        }
        let name = update.name.as_deref().map(normalize_name).transpose()?;
        let profile = update.profile.clone().map(normalize_profile).transpose()?;
        self.update_config(|config| {
            let printer = config
                .bluetooth_printers
                .iter_mut()
                .find(|p| p.id == id)
                .ok_or_else(|| not_found(id))?;
            if let Some(name) = &name {
                printer.name.clone_from(name);
            }
            if let Some(profile) = &profile {
                printer.profile.clone_from(profile);
            }
            Ok(())
        })?;
        self.publish_printers();
        self.find_printer(id)
    }

    /// Renames, re-profiles or re-addresses a printer. Changing the
    /// connection of an IPP printer contacts it first. Blocking (network
    /// I/O); call from a blocking thread.
    pub(crate) fn update_printer(
        self: &Arc<Self>,
        id: &str,
        update: PrinterUpdate,
    ) -> Result<Printer, AgentError> {
        if is_bluetooth_printer_id(id) {
            return self.update_bluetooth_printer(id, update);
        }
        let agent = lock(&self.config)
            .network_printers
            .iter()
            .find(|p| p.id == id && p.protocol == NetworkProtocol::Agent)
            .cloned();
        if let Some(current) = agent {
            return self.update_agent_printer(current, update);
        }
        if update.protocol == Some(NetworkProtocol::Agent) {
            return Err(invalid_config(
                "printers of another computer are added by connecting to it",
            ));
        }
        if update.protocol == Some(NetworkProtocol::Bluetooth) {
            return Err(invalid_config(
                "Bluetooth printers are added with add_bluetooth_printer",
            ));
        }
        let name = update.name.as_deref().map(normalize_name).transpose()?;
        let profile = update.profile.clone().map(normalize_profile).transpose()?;
        if is_network_id(id) {
            let current = lock(&self.config)
                .network_printers
                .iter()
                .find(|p| p.id == id)
                .cloned()
                .ok_or_else(|| not_found(id))?;
            let connection = if update.changes_connection() {
                let mut next = current.clone();
                next.protocol = update.protocol.unwrap_or(current.protocol);
                if let Some(host) = &update.host {
                    next.host = normalize_host(host)?;
                }
                next.port = validate_port(match update.port {
                    Some(port) => port,
                    None if next.protocol != current.protocol => next.protocol.default_port(),
                    None => current.port,
                })?;
                let path = match (&update.path, next.protocol.is_ipp()) {
                    (Some(path), _) => Some(path.as_str()),
                    (None, true) => current.path.as_deref(),
                    (None, false) => None,
                };
                next.path = normalize_path(next.protocol, path)?;
                let probed = self.check_connection(&mut next)?;
                Some((next, probed))
            } else {
                None
            };
            self.update_config(|config| {
                let printer = config
                    .network_printers
                    .iter_mut()
                    .find(|p| p.id == id)
                    .ok_or_else(|| not_found(id))?;
                if let Some(name) = name {
                    printer.name = name;
                }
                if let Some(profile) = profile {
                    printer.profile = profile;
                }
                if let Some((next, _)) = &connection {
                    printer.host.clone_from(&next.host);
                    printer.port = next.port;
                    printer.protocol = next.protocol;
                    printer.path.clone_from(&next.path);
                    printer.tls_pin.clone_from(&next.tls_pin);
                }
                Ok(())
            })?;
            if let Some((next, probed)) = &connection {
                lock(&self.printers).forget_network(id);
                tracing::info!(printer = %id, protocol = ?next.protocol, "network printer re-addressed");
                match probed {
                    Some(info) => self.remember_probe(id, info),
                    None => self.probe_soon(),
                }
            }
        } else {
            self.find_printer(id)?;
            if name.is_some() {
                return Err(AgentError::new(
                    ErrorCode::SystemPrinterReadOnly,
                    "system printer names come from the operating system",
                ));
            }
            if update.changes_connection() {
                return Err(AgentError::new(
                    ErrorCode::SystemPrinterReadOnly,
                    "system printers are reached through the operating system",
                ));
            }
            if let Some(profile) = profile {
                self.update_config(|config| {
                    config.profiles.insert(id.to_owned(), profile);
                    Ok(())
                })?;
            }
        }
        self.publish_printers();
        self.find_printer(id)
    }

    /// Renames a printer of another computer, or moves its peer to a new
    /// address (all printers of that peer follow) after checking the agent
    /// there accepts the stored token. Profile and calibration are set on
    /// the other computer. Blocking (network I/O).
    fn update_agent_printer(
        self: &Arc<Self>,
        current: NetworkPrinterConfig,
        update: PrinterUpdate,
    ) -> Result<Printer, AgentError> {
        let bad_request = |message: &str| AgentError::new(ErrorCode::BadRequest, message);
        if update.profile.is_some() {
            return Err(bad_request(
                "the profile and calibration of a printer of another computer are set on that computer",
            ));
        }
        if update
            .protocol
            .is_some_and(|protocol| protocol != NetworkProtocol::Agent)
            || update.path.is_some()
        {
            return Err(bad_request(
                "a printer of another computer is always reached through its agent",
            ));
        }
        let name = update.name.as_deref().map(normalize_name).transpose()?;
        let id = current.id.as_str();
        let peer_id = current.peer.clone().unwrap_or_default();
        let host = update
            .host
            .as_deref()
            .map(normalize_host)
            .transpose()?
            .unwrap_or_else(|| current.host.clone());
        let port = validate_port(update.port.unwrap_or(current.port))?;
        let moved = host != current.host || port != current.port;
        if moved {
            let peer = self.peer(&peer_id)?;
            self.check_peer_address(&peer, &host, port)?;
        }
        let moved_printers = self.update_config(|config| {
            let printer = config
                .network_printers
                .iter_mut()
                .find(|p| p.id == id)
                .ok_or_else(|| not_found(id))?;
            if let Some(name) = name {
                printer.name = name;
            }
            let mut moved_printers = Vec::new();
            if moved {
                for peer in config.peers.iter_mut().filter(|p| p.id == peer_id) {
                    peer.host.clone_from(&host);
                    peer.port = port;
                }
                for printer in config
                    .network_printers
                    .iter_mut()
                    .filter(|p| p.peer.as_deref() == Some(peer_id.as_str()))
                {
                    printer.host.clone_from(&host);
                    printer.port = port;
                    moved_printers.push(printer.id.clone());
                }
            }
            Ok(moved_printers)
        })?;
        if moved {
            let mut cache = lock(&self.printers);
            for printer in &moved_printers {
                cache.forget_network(printer);
            }
            drop(cache);
            tracing::info!(peer = %peer_id, "peer re-addressed");
            self.probe_soon();
        }
        self.publish_printers();
        self.find_printer(id)
    }

    /// Deletes a configured network or Bluetooth printer, or hides a system printer from the agent
    /// (the OS keeps it; [`Inner::restore_printer`] shows it again). The
    /// last printer of a peer takes the peer (and its token) with it; the
    /// other computer keeps this one as a paired device until revoked.
    pub(crate) fn remove_printer(&self, id: &str) -> Result<(), AgentError> {
        let network = is_network_id(id);
        let bluetooth = is_bluetooth_printer_id(id);
        if !network && !bluetooth {
            self.find_printer(id)?;
        }
        let mut forgotten_peer = None;
        let cleared_default = self.update_config(|config| {
            if network {
                let index = config
                    .network_printers
                    .iter()
                    .position(|p| p.id == id)
                    .ok_or_else(|| not_found(id))?;
                let removed = config.network_printers.remove(index);
                if let Some(peer) = removed.peer
                    && !config
                        .network_printers
                        .iter()
                        .any(|p| p.peer.as_ref() == Some(&peer))
                {
                    config.peers.retain(|p| p.id != peer);
                    forgotten_peer = Some(peer);
                }
            } else if bluetooth {
                let index = config
                    .bluetooth_printers
                    .iter()
                    .position(|p| p.id == id)
                    .ok_or_else(|| not_found(id))?;
                config.bluetooth_printers.remove(index);
            } else {
                config.hidden_printers.insert(id.to_owned());
                config.profiles.remove(id);
            }
            config.shared_printers.remove(id);
            let cleared = config.default_printer.as_deref() == Some(id);
            if cleared {
                config.default_printer = None;
            }
            Ok(cleared)
        })?;
        if network || bluetooth {
            lock(&self.printers).forget_network(id);
            tracing::info!(printer = %id, "configured printer removed");
            if let Some(peer) = forgotten_peer {
                tracing::info!(%peer, "peer forgotten with its last printer");
            }
        } else {
            tracing::info!(printer = %id, "system printer hidden");
        }
        if cleared_default {
            self.emit(Event::Settings {
                settings: self.settings(),
            });
        }
        self.announce_printers();
        Ok(())
    }

    /// Hidden system printers the OS still reports. Ids it no longer lists
    /// stay hidden in the configuration in case the printer comes back.
    pub(crate) fn hidden_printers(&self) -> Vec<HiddenPrinter> {
        let config = lock(&self.config);
        let cache = lock(&self.printers);
        cache
            .system
            .iter()
            .filter(|p| config.hidden_printers.contains(&p.id))
            .map(|p| HiddenPrinter {
                id: p.id.clone(),
                name: p.display_name.clone(),
            })
            .collect()
    }

    /// Shows a hidden system printer again. Errors: `printer_not_found`
    /// when `id` is not hidden.
    pub(crate) fn restore_printer(&self, id: &str) -> Result<(), AgentError> {
        self.update_config(|config| {
            if config.hidden_printers.remove(id) {
                Ok(())
            } else {
                Err(not_found(id))
            }
        })?;
        tracing::info!(printer = %id, "system printer restored");
        self.announce_printers();
        Ok(())
    }

    pub(crate) fn set_default_printer(&self, id: Option<&str>) -> Result<(), AgentError> {
        if let Some(id) = id {
            self.find_printer(id)?;
        }
        self.update_config(|config| {
            config.default_printer = id.map(str::to_owned);
            Ok(())
        })?;
        self.emit(Event::Settings {
            settings: self.settings(),
        });
        self.publish_printers();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tspl(media: Option<Media>) -> PrinterProfile {
        PrinterProfile {
            media,
            ..PrinterProfile::default()
        }
    }

    fn label(width_mm: f32, height_mm: Option<f32>, gap_mm: f32) -> Option<Media> {
        Some(Media {
            width_mm,
            height_mm,
            gap_mm,
        })
    }

    #[test]
    fn hosts_are_validated_and_normalized() {
        assert_eq!(normalize_host(" 192.168.1.50 ").unwrap(), "192.168.1.50");
        assert_eq!(normalize_host("[FE80::1]").unwrap(), "fe80::1");
        assert_eq!(normalize_host("Printer-1.LAN").unwrap(), "printer-1.lan");
        for bad in [
            "",
            "0.0.0.0",
            "224.0.0.1",
            "192.168.1.50:9100",
            "http://printer",
            "-bad.lan",
            "a b",
            "printer/path",
        ] {
            assert_eq!(
                normalize_host(bad).unwrap_err().code,
                ErrorCode::InvalidPrinterConfig,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn profiles_are_validated() {
        let profile = normalize_profile(PrinterProfile {
            language: CommandLanguage::Tspl,
            dpi: 203,
            encoding: " GBK ".to_owned(),
            media: None,
            calibration: Default::default(),
        })
        .unwrap();
        assert_eq!(profile.encoding, "gbk");
        for (dpi, encoding) in [
            (99, "gbk"),
            (601, "gbk"),
            (203, "klingon"),
            (203, "utf-16le"),
        ] {
            let profile = PrinterProfile {
                language: CommandLanguage::Tspl,
                dpi,
                encoding: encoding.to_owned(),
                media: None,
                calibration: Default::default(),
            };
            assert!(normalize_profile(profile).is_err(), "{dpi} {encoding}");
        }
    }

    #[test]
    fn media_is_validated_and_normalized() {
        for media in [
            label(10.0, Some(10.0), 0.0),
            label(300.0, Some(2000.0), 20.0),
            label(80.0, None, 0.0),
        ] {
            assert_eq!(normalize_profile(tspl(media)).unwrap().media, media);
        }
        for media in [
            label(9.9, Some(40.0), 2.0),
            label(300.5, Some(40.0), 2.0),
            label(f32::NAN, Some(40.0), 2.0),
            label(60.0, Some(9.0), 2.0),
            label(60.0, Some(2000.5), 2.0),
            label(60.0, Some(f32::INFINITY), 2.0),
            label(60.0, Some(40.0), -1.0),
            label(60.0, Some(40.0), 20.5),
            label(60.0, Some(40.0), f32::NAN),
        ] {
            assert_eq!(
                normalize_profile(tspl(media)).unwrap_err().code,
                ErrorCode::InvalidPrinterConfig,
                "{media:?}"
            );
        }
        // Rolls have no gap.
        assert_eq!(
            normalize_profile(tspl(label(80.0, None, 3.0)))
                .unwrap()
                .media,
            label(80.0, None, 0.0)
        );
        let negative_zero = normalize_profile(tspl(label(60.0, Some(40.0), -0.0))).unwrap();
        assert!(negative_zero.media.unwrap().gap_mm.is_sign_positive());
    }

    fn calibrated(calibration: Calibration) -> PrinterProfile {
        PrinterProfile {
            calibration,
            ..PrinterProfile::default()
        }
    }

    #[test]
    fn calibration_is_validated_and_rounded() {
        let edges = Calibration {
            offset_x_mm: -20.0,
            offset_y_mm: 20.0,
            scale_x_percent: 90.0,
            scale_y_percent: 110.0,
            rotate180: true,
            darkness: Some(15),
            speed: Some(14),
        };
        assert_eq!(
            normalize_profile(calibrated(edges)).unwrap().calibration,
            edges
        );
        let low = Calibration {
            darkness: Some(0),
            speed: Some(1),
            ..Calibration::default()
        };
        assert_eq!(normalize_profile(calibrated(low)).unwrap().calibration, low);

        let rounded = normalize_profile(calibrated(Calibration {
            offset_x_mm: 1.26,
            offset_y_mm: -0.04,
            scale_x_percent: 99.96,
            scale_y_percent: 100.04,
            ..Calibration::default()
        }))
        .unwrap()
        .calibration;
        assert_eq!(rounded.offset_x_mm, 1.3);
        assert_eq!(rounded.scale_x_percent, 100.0);
        // Values that round to the identity are the identity (no -0.0).
        assert!(rounded.offset_y_mm.is_sign_positive());
        assert!(
            Calibration {
                offset_x_mm: 0.0,
                scale_x_percent: 100.0,
                ..rounded
            }
            .is_identity()
        );

        let invalid = [
            (
                "offsetXMm",
                Calibration {
                    offset_x_mm: -20.01,
                    ..Calibration::default()
                },
            ),
            (
                "offsetYMm",
                Calibration {
                    offset_y_mm: f32::NAN,
                    ..Calibration::default()
                },
            ),
            (
                "scaleXPercent",
                Calibration {
                    scale_x_percent: 89.9,
                    ..Calibration::default()
                },
            ),
            (
                "scaleYPercent",
                Calibration {
                    scale_y_percent: f32::INFINITY,
                    ..Calibration::default()
                },
            ),
            (
                "darkness",
                Calibration {
                    darkness: Some(16),
                    ..Calibration::default()
                },
            ),
            (
                "speed",
                Calibration {
                    speed: Some(0),
                    ..Calibration::default()
                },
            ),
            (
                "speed",
                Calibration {
                    speed: Some(15),
                    ..Calibration::default()
                },
            ),
        ];
        for (field, calibration) in invalid {
            let err = normalize_profile(calibrated(calibration)).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidPrinterConfig, "{calibration:?}");
            assert!(err.message.contains(field), "{}", err.message);
        }
    }

    #[test]
    fn raw_capabilities_follow_the_profile() {
        let none = raw_capabilities(&tspl(None));
        assert!(!none.documents);
        assert!(none.papers.is_empty());
        assert_eq!(none.default_paper, None);
        assert_eq!(none.dpi, Some(203));

        let labels = raw_capabilities(&tspl(label(100.0, Some(150.0), 3.0)));
        assert!(labels.documents);
        assert_eq!(
            labels.papers,
            vec![Paper {
                id: "media".to_owned(),
                name: "100 x 150 mm".to_owned(),
                width_mm: 100.0,
                height_mm: 150.0,
            }]
        );
        assert_eq!(labels.default_paper.as_deref(), Some("media"));
        assert!(!labels.custom_paper && !labels.duplex && !labels.color);
        assert!(labels.trays.is_empty());

        let roll = raw_capabilities(&tspl(label(80.0, None, 0.0)));
        assert_eq!(roll.papers[0].name, "80 mm roll");
        assert_eq!(roll.papers[0].height_mm, 0.0);

        let no_language = raw_capabilities(&PrinterProfile {
            language: CommandLanguage::None,
            ..tspl(label(100.0, Some(150.0), 3.0))
        });
        assert!(!no_language.documents);
    }

    #[test]
    fn raw_document_errors_name_the_missing_setting() {
        assert_eq!(
            raw_document_error(&tspl(None)).unwrap().code,
            ErrorCode::MediaRequired
        );
        let no_language = PrinterProfile {
            language: CommandLanguage::None,
            ..tspl(label(60.0, Some(40.0), 2.0))
        };
        assert_eq!(
            raw_document_error(&no_language).unwrap().code,
            ErrorCode::DocumentsNotSupported
        );
        assert!(raw_document_error(&tspl(label(60.0, Some(40.0), 2.0))).is_none());
    }

    #[test]
    fn ipp_paths_are_normalized() {
        let ipp = NetworkProtocol::Ipp;
        assert_eq!(
            normalize_path(ipp, None).unwrap().as_deref(),
            Some("/ipp/print")
        );
        assert_eq!(
            normalize_path(ipp, Some("  ")).unwrap().as_deref(),
            Some("/ipp/print")
        );
        assert_eq!(
            normalize_path(ipp, Some("ipp/printer")).unwrap().as_deref(),
            Some("/ipp/printer")
        );
        assert_eq!(
            normalize_path(NetworkProtocol::Ipps, Some("/printers/Office"))
                .unwrap()
                .as_deref(),
            Some("/printers/Office")
        );
        for bad in ["/a b", "/a#b", "/中文", "/a\r\nHost: x"] {
            assert!(normalize_path(ipp, Some(bad)).is_err(), "{bad:?}");
        }
        assert!(normalize_path(ipp, Some(&format!("/{}", "a".repeat(255)))).is_err());
        assert_eq!(normalize_path(NetworkProtocol::Raw, None).unwrap(), None);
        assert_eq!(
            normalize_path(NetworkProtocol::Raw, Some("")).unwrap(),
            None
        );
        assert!(normalize_path(NetworkProtocol::Raw, Some("/ipp/print")).is_err());
    }

    fn entry(protocol: NetworkProtocol) -> NetworkPrinterConfig {
        NetworkPrinterConfig {
            id: "net-0123456789ab".to_owned(),
            name: "x".to_owned(),
            host: "fe80::1".to_owned(),
            port: protocol.default_port(),
            protocol,
            path: protocol.is_ipp().then(|| DEFAULT_IPP_PATH.to_owned()),
            tls_pin: (protocol == NetworkProtocol::Ipps).then(|| "ab".repeat(32)),
            profile: PrinterProfile::default(),
            peer: (protocol == NetworkProtocol::Agent).then(|| "peer-0123456789abcdef".to_owned()),
            remote_printer: (protocol == NetworkProtocol::Agent)
                .then(|| "sys-0123456789ab".to_owned()),
        }
    }

    #[test]
    fn addresses_bracket_ipv6() {
        let mut printer = entry(NetworkProtocol::Raw);
        assert_eq!(printer.address(), "[fe80::1]:9100");
        printer.host = "printer.lan".to_owned();
        assert_eq!(printer.address(), "printer.lan:9100");
        assert!(printer.validate().is_ok());
    }

    #[test]
    fn stored_entries_must_be_consistent_with_their_protocol() {
        for protocol in [
            NetworkProtocol::Raw,
            NetworkProtocol::Ipp,
            NetworkProtocol::Ipps,
            NetworkProtocol::Agent,
        ] {
            assert!(entry(protocol).validate().is_ok(), "{protocol:?}");
        }
        let mut agent_with_path = entry(NetworkProtocol::Agent);
        agent_with_path.path = Some("/ipp/print".to_owned());
        let mut agent_without_peer = entry(NetworkProtocol::Agent);
        agent_without_peer.peer = None;
        let mut agent_bad_remote = entry(NetworkProtocol::Agent);
        agent_bad_remote.remote_printer = Some("../jobs".to_owned());
        let mut raw_with_peer = entry(NetworkProtocol::Raw);
        raw_with_peer.peer = Some("peer-0123456789abcdef".to_owned());
        for bad in [
            agent_with_path,
            agent_without_peer,
            agent_bad_remote,
            raw_with_peer,
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
        let mut raw_with_path = entry(NetworkProtocol::Raw);
        raw_with_path.path = Some("/ipp/print".to_owned());
        let mut ipp_without_path = entry(NetworkProtocol::Ipp);
        ipp_without_path.path = None;
        let mut ipp_with_pin = entry(NetworkProtocol::Ipp);
        ipp_with_pin.tls_pin = Some("ab".repeat(32));
        let mut ipps_without_pin = entry(NetworkProtocol::Ipps);
        ipps_without_pin.tls_pin = None;
        let mut ipps_bad_pin = entry(NetworkProtocol::Ipps);
        ipps_bad_pin.tls_pin = Some("AB".repeat(32));
        for bad in [
            raw_with_path,
            ipp_without_path,
            ipp_with_pin,
            ipps_without_pin,
            ipps_bad_pin,
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn ipp_targets_carry_path_tls_and_pin() {
        let target = entry(NetworkProtocol::Ipps).ipp_target();
        assert_eq!(
            target,
            IppTarget {
                host: "fe80::1".to_owned(),
                port: 631,
                path: "/ipp/print".to_owned(),
                tls: true,
                pin: Some("ab".repeat(32)),
                socket: None,
                user: None,
            }
        );
        assert!(!entry(NetworkProtocol::Ipp).ipp_target().tls);
    }

    #[test]
    fn failed_ipp_probes_map_to_a_status() {
        let unreachable = ipp_failure_status(&AgentError::new(ErrorCode::ConnectTimeout, ""));
        assert_eq!(unreachable.state, PrinterState::Offline);
        assert_eq!(unreachable.details, vec![StatusDetail::Unreachable]);
        let pin = ipp_failure_status(&AgentError::new(ErrorCode::TlsPinMismatch, ""));
        assert_eq!(pin.state, PrinterState::Error);
    }

    #[test]
    fn printer_id_shapes() {
        assert!(is_system_id(&ids::system_printer_id("Gprinter GP-1134T")));
        assert!(is_network_id("net-0123456789ab"));
        for bad in ["net-0123456789ab", "sys-0123456789AB", "sys-0123", "sys-"] {
            assert!(!is_system_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn readiness_blocks_offline_paused_and_error() {
        let status = |state| PrinterStatus {
            state,
            details: Vec::new(),
            spooler_jobs: None,
        };
        assert_eq!(
            readiness_error(&status(PrinterState::Offline))
                .unwrap()
                .code,
            ErrorCode::PrinterOffline
        );
        assert_eq!(
            readiness_error(&status(PrinterState::Paused)).unwrap().code,
            ErrorCode::PrinterPaused
        );
        assert_eq!(
            readiness_error(&status(PrinterState::Error)).unwrap().code,
            ErrorCode::PrinterError
        );
        for state in [
            PrinterState::Ready,
            PrinterState::Busy,
            PrinterState::Unknown,
        ] {
            assert!(readiness_error(&status(state)).is_none());
        }
    }
}

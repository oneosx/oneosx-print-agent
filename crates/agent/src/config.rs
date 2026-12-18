//! Persistent configuration: `<data_dir>/config.json`.
//!
//! Written atomically (temporary file + rename), readable only by the user
//! on Unix. A file that cannot be parsed is moved aside and replaced by
//! defaults, so a damaged file never keeps the agent from starting.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Deserializer, Serialize};

use crate::access::{self, ApprovedOrigin};
use crate::clock;
use crate::error::{AgentError, ErrorCode};
use crate::model::{PrinterProfile, UiLanguage};
use crate::printers::{self, BluetoothPrinterConfig, NetworkPrinterConfig};

pub(crate) const CONFIG_VERSION: u32 = 1;
const FILE_NAME: &str = "config.json";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Config {
    pub version: u32,
    #[serde(default)]
    pub lan_enabled: bool,
    /// Bluetooth access (advertising the agent's GATT service).
    #[serde(default)]
    pub bluetooth_enabled: bool,
    /// Random per-install id (32 lowercase hex chars), created on first
    /// start; names the agent over Bluetooth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_id: Option<String>,
    /// User-chosen default printer id.
    #[serde(default)]
    pub default_printer: Option<String>,
    /// UI and tray language; absent follows the system.
    #[serde(
        default,
        deserialize_with = "lenient_language",
        skip_serializing_if = "Option::is_none"
    )]
    pub language: Option<UiLanguage>,
    /// Daily check for a newer version (it only informs).
    #[serde(default = "enabled")]
    pub update_check: bool,
    #[serde(default)]
    pub origins: Vec<ApprovedOrigin>,
    #[serde(default)]
    pub devices: Vec<StoredDevice>,
    #[serde(default)]
    pub network_printers: Vec<NetworkPrinterConfig>,
    /// User-configured BLE GATT printers; never scanned automatically.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bluetooth_printers: Vec<BluetoothPrinterConfig>,
    /// Profile overrides of system printers, by printer id.
    #[serde(default)]
    pub profiles: BTreeMap<String, PrinterProfile>,
    /// System printer ids the user hid from the agent. Kept while the OS
    /// does not list them, so a printer that reappears stays hidden.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub hidden_printers: BTreeSet<String>,
    /// Virtual RAW ports, sorted by port.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raw_ports: Vec<crate::raw_port::RawPortConfig>,
    /// Cloud relay connection and identity.
    #[serde(default, skip_serializing_if = "crate::relay::RelayConfig::is_empty")]
    pub relay: crate::relay::RelayConfig,
    /// Other computers' agents that agent printers forward to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<crate::peer::PeerConfig>,
    /// Printer ids shared on the LAN as AirPrint / Mopria printers.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub shared_printers: BTreeSet<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            lan_enabled: false,
            bluetooth_enabled: false,
            install_id: None,
            default_printer: None,
            language: None,
            update_check: true,
            origins: Vec::new(),
            devices: Vec::new(),
            network_printers: Vec::new(),
            bluetooth_printers: Vec::new(),
            profiles: BTreeMap::new(),
            hidden_printers: BTreeSet::new(),
            raw_ports: Vec::new(),
            relay: crate::relay::RelayConfig::default(),
            peers: Vec::new(),
            shared_printers: BTreeSet::new(),
        }
    }
}

/// A paired device. Only the SHA-256 of its token is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredDevice {
    pub id: String,
    pub name: String,
    pub paired_at: String,
    /// Lowercase hex SHA-256 of the bearer token.
    pub token_sha256: String,
    /// Devices paired over the cloud relay: their AES-256-GCM key (32
    /// bytes, base64url without padding).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_key: Option<String>,
}

/// Whether `id` is an install id as the agent writes it.
pub(crate) fn is_install_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn enabled() -> bool {
    true
}

impl Config {
    /// Drops entries a hand-edited file may have broken, keeping the rest.
    fn sanitize(mut self) -> Self {
        if let Some(id) = &self.install_id
            && !keep(is_install_id(id), "install id", id)
        {
            self.install_id = None;
        }
        let mut seen = HashSet::new();
        self.origins.retain(|entry| {
            let valid = access::normalize_origin(&entry.origin).is_ok_and(|o| o == entry.origin);
            keep(
                valid && seen.insert(entry.origin.clone()),
                "origin",
                &entry.origin,
            )
        });
        let mut seen = HashSet::new();
        self.devices.retain(|device| {
            let valid = device.token_sha256.len() == 64
                && device
                    .token_sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && !device.id.is_empty();
            keep(
                valid && seen.insert(device.id.clone()),
                "device",
                &device.id,
            )
        });
        let mut seen = HashSet::new();
        self.network_printers.retain(|printer| {
            let valid = printers::is_network_id(&printer.id) && printer.validate().is_ok();
            keep(
                valid && seen.insert(printer.id.clone()),
                "network printer",
                &printer.id,
            )
        });
        let mut seen_bt = HashSet::new();
        self.bluetooth_printers.retain(|printer| {
            let valid = printers::is_bluetooth_printer_id(&printer.id)
                && printer.validate().is_ok()
                && seen_bt.insert(printer.id.clone());
            keep(valid, "Bluetooth printer", &printer.id)
        });
        self.profiles.retain(|id, profile| {
            keep(
                printers::validate_profile(profile).is_ok(),
                "printer profile",
                id,
            )
        });
        self.hidden_printers
            .retain(|id| keep(printers::is_system_id(id), "hidden printer", id));
        crate::raw_port::sanitize(&mut self.raw_ports);
        crate::relay::sanitize(&mut self.relay, &mut self.devices);
        crate::peer::sanitize(&mut self.peers, &mut self.network_printers);
        let network_printers = &self.network_printers;
        let bluetooth_printers = &self.bluetooth_printers;
        self.shared_printers.retain(|id| {
            let valid = printers::is_system_id(id)
                || network_printers.iter().any(|printer| printer.id == *id)
                || bluetooth_printers.iter().any(|printer| printer.id == *id);
            keep(valid, "shared printer", id)
        });
        self
    }
}

/// A language this version does not know (e.g. written by a newer one, or
/// hand-edited) follows the system instead of failing the whole file.
fn lenient_language<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<UiLanguage>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(
        Option::<UiLanguage>::deserialize(&value).unwrap_or_else(|_| {
            tracing::error!(%value, "ignoring unknown language in the configuration");
            None
        }),
    )
}

fn keep(valid: bool, what: &str, id: &str) -> bool {
    if !valid {
        tracing::error!(entry = %id, "dropping invalid {what} from the configuration");
    }
    valid
}

pub(crate) struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(FILE_NAME),
        }
    }

    /// Reads the configuration; defaults when the file does not exist. An
    /// unparsable file is renamed to `config.json.bad-<timestamp>`.
    ///
    /// Errors: `internal` when the file exists but cannot be read.
    pub(crate) fn load(&self) -> Result<Config, AgentError> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(err) => {
                return Err(AgentError::new(
                    ErrorCode::Internal,
                    format!("cannot read {}: {err}", self.path.display()),
                ));
            }
        };
        match parse(&bytes) {
            Ok(config) => Ok(config.sanitize()),
            Err(reason) => {
                self.quarantine(&reason);
                Ok(Config::default())
            }
        }
    }

    fn quarantine(&self, reason: &str) {
        let mut name = self.path.as_os_str().to_owned();
        name.push(format!(".bad-{}", clock::compact(SystemTime::now())));
        let bad = PathBuf::from(name);
        match fs::rename(&self.path, &bad) {
            Ok(()) => tracing::error!(
                path = %self.path.display(),
                moved_to = %bad.display(),
                %reason,
                "configuration is corrupt; starting with defaults"
            ),
            Err(err) => tracing::error!(
                path = %self.path.display(),
                %reason,
                error = %err,
                "configuration is corrupt and could not be moved aside; starting with defaults"
            ),
        }
    }

    /// Writes `config` atomically. Errors: `internal`.
    pub(crate) fn save(&self, config: &Config) -> Result<(), AgentError> {
        let internal = |err: io::Error| {
            AgentError::new(
                ErrorCode::Internal,
                format!("cannot write {}: {err}", self.path.display()),
            )
        };
        let mut json = serde_json::to_vec_pretty(config).map_err(|err| {
            AgentError::new(
                ErrorCode::Internal,
                format!("cannot encode configuration: {err}"),
            )
        })?;
        json.push(b'\n');
        let mut tmp_name = self.path.as_os_str().to_owned();
        tmp_name.push(".tmp");
        let tmp = PathBuf::from(tmp_name);
        match fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(internal(err)),
        }
        let mut file = private_file(&tmp).map_err(internal)?;
        file.write_all(&json).map_err(internal)?;
        file.sync_all().map_err(internal)?;
        drop(file);
        fs::rename(&tmp, &self.path).map_err(internal)
    }
}

fn parse(bytes: &[u8]) -> Result<Config, String> {
    let config: Config = serde_json::from_slice(bytes).map_err(|err| err.to_string())?;
    if config.version != CONFIG_VERSION {
        return Err(format!(
            "unsupported configuration version {}",
            config.version
        ));
    }
    Ok(config)
}

/// Creates a new file only the current user can read and write.
fn private_file(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use crate::model::{CommandLanguage, Media};
    use crate::printers::NetworkProtocol;

    use super::*;

    fn sample() -> Config {
        let mut config = Config {
            lan_enabled: true,
            default_printer: Some("net-0123456789ab".to_owned()),
            ..Config::default()
        };
        config.origins.push(ApprovedOrigin {
            origin: "https://oneosx.com".to_owned(),
            approved_at: "2026-12-16T08:00:00.000Z".to_owned(),
        });
        config.devices.push(StoredDevice {
            id: "dev_0011223344556677".to_owned(),
            name: "iPhone 15".to_owned(),
            paired_at: "2026-12-16T08:00:00.000Z".to_owned(),
            token_sha256: crate::ids::sha256_hex(b"token"),
            relay_key: None,
        });
        config.install_id = Some("0123456789abcdef0123456789abcdef".to_owned());
        config.bluetooth_enabled = true;
        config.language = Some(UiLanguage::PtBr);
        config.network_printers.push(NetworkPrinterConfig {
            id: "net-0123456789ab".to_owned(),
            name: "Warehouse".to_owned(),
            host: "192.168.1.50".to_owned(),
            port: 9100,
            protocol: NetworkProtocol::Raw,
            path: None,
            tls_pin: None,
            profile: PrinterProfile {
                media: Some(Media {
                    width_mm: 100.0,
                    height_mm: Some(150.0),
                    gap_mm: 3.0,
                }),
                ..PrinterProfile::default()
            },
            peer: None,
            remote_printer: None,
        });
        config.network_printers.push(NetworkPrinterConfig {
            id: "net-0123456789ac".to_owned(),
            name: "Office".to_owned(),
            host: "printer.lan".to_owned(),
            port: 631,
            protocol: NetworkProtocol::Ipps,
            path: Some("/ipp/print".to_owned()),
            tls_pin: Some("0f".repeat(32)),
            profile: PrinterProfile {
                language: CommandLanguage::None,
                dpi: 300,
                encoding: "utf-8".to_owned(),
                media: None,
                calibration: Default::default(),
            },
            peer: None,
            remote_printer: None,
        });
        config.profiles.insert(
            "sys-3f9a1c0d2b7e".to_owned(),
            PrinterProfile {
                language: CommandLanguage::Zpl,
                dpi: 300,
                encoding: "utf-8".to_owned(),
                media: None,
                calibration: Default::default(),
            },
        );
        config.hidden_printers.insert("sys-0123456789ab".to_owned());
        config
    }

    #[test]
    fn round_trips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        assert_eq!(store.load().unwrap(), Config::default());
        let config = sample();
        store.save(&config).unwrap();
        assert_eq!(store.load().unwrap(), config);
        // Overwriting an existing file works too and leaves no temp file.
        store.save(&Config::default()).unwrap();
        assert_eq!(store.load().unwrap(), Config::default());
        assert!(!dir.path().join("config.json.tmp").exists());

        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap()).unwrap();
        assert_eq!(raw["version"], 1);
        assert!(raw.get("language").is_none(), "{raw}");
        assert!(raw.get("hiddenPrinters").is_none(), "{raw}");

        store.save(&config).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join("config.json")).unwrap()).unwrap();
        assert_eq!(raw["language"], "pt-BR");
        assert_eq!(raw["hiddenPrinters"][0], "sys-0123456789ab");
    }

    #[test]
    fn unknown_language_follows_the_system() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        for language in [r#""xx""#, "42", "null"] {
            fs::write(
                dir.path().join("config.json"),
                format!(r#"{{"version":1,"lanEnabled":true,"language":{language}}}"#),
            )
            .unwrap();
            let config = store.load().unwrap();
            assert_eq!(config.language, None, "{language}");
            assert!(config.lan_enabled, "{language}");
        }
        fs::write(
            dir.path().join("config.json"),
            br#"{"version":1,"language":"zh-TW"}"#,
        )
        .unwrap();
        assert_eq!(store.load().unwrap().language, Some(UiLanguage::ZhTw));
    }

    #[cfg(unix)]
    #[test]
    fn file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        store.save(&sample()).unwrap();
        let mode = fs::metadata(dir.path().join("config.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn corrupt_file_is_quarantined() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(&path, b"{\"version\":1,\"lanEnabled\":").unwrap();
        let store = ConfigStore::new(dir.path());
        assert_eq!(store.load().unwrap(), Config::default());
        assert!(!path.exists());
        let moved: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(moved.len(), 1, "{moved:?}");
        assert!(moved[0].starts_with("config.json.bad-"), "{moved:?}");
        assert_eq!(
            fs::read(dir.path().join(&moved[0])).unwrap(),
            b"{\"version\":1,\"lanEnabled\":"
        );
    }

    #[test]
    fn unknown_version_is_quarantined() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("config.json"), b"{\"version\":2}").unwrap();
        let store = ConfigStore::new(dir.path());
        assert_eq!(store.load().unwrap(), Config::default());
        assert!(!dir.path().join("config.json").exists());
    }

    #[test]
    fn invalid_entries_are_dropped_individually() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = sample();
        config.origins.push(ApprovedOrigin {
            origin: "HTTPS://Upper.example".to_owned(),
            approved_at: String::new(),
        });
        config.devices.push(StoredDevice {
            id: "dev_x".to_owned(),
            name: "x".to_owned(),
            paired_at: String::new(),
            token_sha256: "plaintext-token".to_owned(),
            relay_key: None,
        });
        let mut bad_printer = config.network_printers[0].clone();
        bad_printer.id = "net-ffffffffffff".to_owned();
        bad_printer.port = 0;
        config.network_printers.push(bad_printer);
        let mut bad_media = config.network_printers[0].clone();
        bad_media.id = "net-fffffffffffe".to_owned();
        bad_media.profile.media = Some(Media {
            width_mm: 500.0,
            height_mm: None,
            gap_mm: 0.0,
        });
        config.network_printers.push(bad_media);
        let mut unpinned = config.network_printers[1].clone();
        unpinned.id = "net-fffffffffffd".to_owned();
        unpinned.tls_pin = None;
        config.network_printers.push(unpinned);
        config.hidden_printers.insert("net-0123456789ab".to_owned());
        let store = ConfigStore::new(dir.path());
        store.save(&config).unwrap();
        assert_eq!(store.load().unwrap(), sample());

        config.install_id = Some("not-hex".to_owned());
        store.save(&config).unwrap();
        assert_eq!(store.load().unwrap().install_id, None);
    }

    #[test]
    fn bluetooth_printers_round_trip_and_drop_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        let mut config = Config::default();
        config.bluetooth_printers.push(BluetoothPrinterConfig {
            id: "bt-0123456789ab".to_owned(),
            name: "Label BT".to_owned(),
            device_id: "AA:BB:CC:DD:EE:FF".to_owned(),
            service_uuid: "0000ffe0-0000-1000-8000-00805f9b34fb".to_owned(),
            characteristic_uuid: "0000ffe1-0000-1000-8000-00805f9b34fb".to_owned(),
            profile: PrinterProfile::default(),
        });
        store.save(&config).unwrap();
        assert_eq!(
            store.load().unwrap().bluetooth_printers,
            config.bluetooth_printers
        );

        let mut invalid = config.clone();
        invalid.bluetooth_printers[0].service_uuid = "not-a-uuid".to_owned();
        store.save(&invalid).unwrap();
        assert!(store.load().unwrap().bluetooth_printers.is_empty());
    }

    #[test]
    fn m2_network_printers_load_as_raw() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("config.json"),
            br#"{"version":1,"lanEnabled":true,"networkPrinters":[{"id":"net-0123456789ab","name":"Warehouse","host":"192.168.1.50","port":9100,"profile":{"language":"tspl","dpi":203,"encoding":"gbk"}}]}"#,
        )
        .unwrap();
        let config = ConfigStore::new(dir.path()).load().unwrap();
        assert!(!config.bluetooth_enabled);
        assert_eq!(config.install_id, None);
        let printer = &config.network_printers[0];
        assert_eq!(printer.protocol, NetworkProtocol::Raw);
        assert_eq!(printer.path, None);
        assert_eq!(printer.tls_pin, None);
        assert_eq!(printer.profile.media, None);
    }
}

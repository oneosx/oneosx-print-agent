//! Printer registry: system printers reported by the OS plus user-configured
//! RAW TCP network printers, profiles, the default printer and status.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::agent::{Inner, lock};
use crate::config::Config;
use crate::error::{AgentError, ErrorCode};
use crate::events::Event;
use crate::ids;
use crate::model::{Capabilities, PrinterProfile, PrinterState, PrinterStatus};
use crate::net;
use crate::system::SystemPrinter;

pub(crate) const DEFAULT_RAW_PORT: u16 = 9100;
const MAX_NAME_CHARS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrinterKind {
    System,
    Network,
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
    /// `host:port` of network printers. Only exposed over IPC, never HTTP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewNetworkPrinter {
    pub name: String,
    /// IP literal or DNS name, without port.
    pub host: String,
    /// Default 9100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<PrinterProfile>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrinterUpdate {
    /// Network printers only; system printer names come from the OS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<PrinterProfile>,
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
    pub profile: PrinterProfile,
}

fn default_raw_port() -> u16 {
    DEFAULT_RAW_PORT
}

impl NetworkPrinterConfig {
    /// Whether the entry is in the canonical form the agent writes.
    pub(crate) fn validate(&self) -> Result<(), AgentError> {
        let canonical = (
            normalize_name(&self.name)?,
            normalize_host(&self.host)?,
            validate_port(self.port)?,
            normalize_profile(self.profile.clone())?,
        );
        if canonical
            != (
                self.name.clone(),
                self.host.clone(),
                self.port,
                self.profile.clone(),
            )
        {
            return Err(invalid_config("network printer entry is not normalized"));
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
}

pub(crate) fn is_network_id(id: &str) -> bool {
    id.strip_prefix("net-").is_some_and(|hex| {
        hex.len() == 12
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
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
fn normalize_host(host: &str) -> Result<String, AgentError> {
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

pub(crate) fn validate_profile(profile: &PrinterProfile) -> Result<(), AgentError> {
    if !(100..=600).contains(&profile.dpi) {
        return Err(invalid_config("profile.dpi must be 100..=600"));
    }
    match encoding_rs::Encoding::for_label(profile.encoding.as_bytes()) {
        // UTF-16 and "replacement" can only decode; text could not be sent.
        Some(encoding) if encoding.output_encoding() == encoding => Ok(()),
        _ => Err(invalid_config(format!(
            "profile.encoding {:?} is not a supported encoding label",
            profile.encoding
        ))),
    }
}

fn normalize_profile(mut profile: PrinterProfile) -> Result<PrinterProfile, AgentError> {
    profile.encoding = profile.encoding.trim().to_ascii_lowercase();
    validate_profile(&profile)?;
    Ok(profile)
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

#[derive(Debug, Clone)]
struct SystemEntry {
    id: String,
    name: String,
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
    published: Option<Vec<Printer>>,
    listing_failed: bool,
}

/// RAW TCP printers do not accept document jobs until M3.
fn network_capabilities(profile: &PrinterProfile) -> Capabilities {
    Capabilities {
        documents: false,
        papers: Vec::new(),
        default_paper: None,
        custom_paper: false,
        trays: Vec::new(),
        duplex: false,
        color: false,
        dpi: Some(profile.dpi),
    }
}

/// Where a job's bytes go.
#[derive(Debug, Clone)]
pub(crate) enum Target {
    System { name: String },
    Network { host: String, port: u16 },
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedPrinter {
    pub id: String,
    pub name: String,
    pub profile: PrinterProfile,
}

fn compose(config: &Config, cache: &PrinterCache) -> Vec<Printer> {
    let exists = |id: &str| {
        cache.system.iter().any(|p| p.id == id)
            || config.network_printers.iter().any(|p| p.id == id)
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
                .map(|p| p.id.as_str())
        });
    let system = cache.system.iter().map(|p| Printer {
        id: p.id.clone(),
        name: p.name.clone(),
        kind: PrinterKind::System,
        is_default: default_id == Some(p.id.as_str()),
        status: p.status.clone(),
        profile: config.profiles.get(&p.id).cloned().unwrap_or_default(),
        address: None,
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
        address: Some(p.address()),
    });
    system.chain(network).collect()
}

/// The HTTP view of printers: never reveals network addresses.
pub(crate) fn without_addresses(mut printers: Vec<Printer>) -> Vec<Printer> {
    for printer in &mut printers {
        printer.address = None;
    }
    printers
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
        })
    }

    /// The current destination of a printer, looked up when a job is sent
    /// so address changes apply to queued jobs.
    pub(crate) fn printer_target(&self, id: &str) -> Option<Target> {
        if is_network_id(id) {
            let config = lock(&self.config);
            config
                .network_printers
                .iter()
                .find(|p| p.id == id)
                .map(|p| Target::Network {
                    host: p.host.clone(),
                    port: p.port,
                })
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
    /// from the cache maintained with the printer list; a cache miss asks the
    /// backend once.
    ///
    /// Errors: `printer_not_found`, or whatever the backend reports.
    pub(crate) fn capabilities(&self, id: &str) -> Result<Capabilities, AgentError> {
        let printer = self
            .printer_list()
            .into_iter()
            .find(|printer| printer.id == id)
            .ok_or_else(|| not_found(id))?;
        match printer.kind {
            PrinterKind::Network => Ok(network_capabilities(&printer.profile)),
            PrinterKind::System => {
                if let Some(capabilities) = lock(&self.printers).capabilities.get(id).cloned() {
                    return Ok(capabilities);
                }
                let capabilities = self.system.capabilities(&printer.name)?;
                lock(&self.printers)
                    .capabilities
                    .insert(id.to_owned(), capabilities.clone());
                Ok(capabilities)
            }
        }
    }

    /// Probes every network printer concurrently on blocking threads.
    pub(crate) async fn refresh_network(&self) {
        let targets: Vec<NetworkPrinterConfig> = lock(&self.config).network_printers.clone();
        let probes: Vec<_> = targets
            .into_iter()
            .map(|printer| {
                let (host, port) = (printer.host.clone(), printer.port);
                (
                    printer,
                    tokio::task::spawn_blocking(move || net::probe(&host, port)),
                )
            })
            .collect();
        let mut results = Vec::with_capacity(probes.len());
        for (printer, probe) in probes {
            let status = probe.await.unwrap_or_else(|_| PrinterStatus::unknown());
            results.push((printer, status));
        }
        {
            let config = lock(&self.config);
            let mut cache = lock(&self.printers);
            for (probed, status) in results {
                // Ignore results for printers removed or re-addressed meanwhile.
                let current = config
                    .network_printers
                    .iter()
                    .any(|p| p.id == probed.id && p.host == probed.host && p.port == probed.port);
                if current {
                    cache.network_status.insert(probed.id, status);
                }
            }
            cache
                .network_status
                .retain(|id, _| config.network_printers.iter().any(|p| &p.id == id));
        }
        self.publish_printers();
    }

    fn probe_soon(self: &Arc<Self>) {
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

    pub(crate) fn add_network_printer(
        self: &Arc<Self>,
        new: NewNetworkPrinter,
    ) -> Result<Printer, AgentError> {
        let printer = NetworkPrinterConfig {
            id: ids::network_printer_id()?,
            name: normalize_name(&new.name)?,
            host: normalize_host(&new.host)?,
            port: validate_port(new.port.unwrap_or(DEFAULT_RAW_PORT))?,
            profile: normalize_profile(new.profile.unwrap_or_default())?,
        };
        let id = printer.id.clone();
        self.update_config(|config| {
            config.network_printers.push(printer);
            Ok(())
        })?;
        tracing::info!(printer = %id, "network printer added");
        self.publish_printers();
        self.probe_soon();
        self.find_printer(&id)
    }

    pub(crate) fn update_printer(
        self: &Arc<Self>,
        id: &str,
        update: PrinterUpdate,
    ) -> Result<Printer, AgentError> {
        let name = update.name.as_deref().map(normalize_name).transpose()?;
        let profile = update.profile.map(normalize_profile).transpose()?;
        if is_network_id(id) {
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
                Ok(())
            })?;
        } else {
            self.find_printer(id)?;
            if name.is_some() {
                return Err(invalid_config(
                    "system printer names come from the operating system",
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

    pub(crate) fn remove_printer(&self, id: &str) -> Result<(), AgentError> {
        if !is_network_id(id) {
            self.find_printer(id)?;
            return Err(AgentError::new(
                ErrorCode::SystemPrinterReadOnly,
                "system printers are managed by the operating system",
            ));
        }
        let cleared_default = self.update_config(|config| {
            let before = config.network_printers.len();
            config.network_printers.retain(|p| p.id != id);
            if config.network_printers.len() == before {
                return Err(not_found(id));
            }
            let cleared = config.default_printer.as_deref() == Some(id);
            if cleared {
                config.default_printer = None;
            }
            Ok(cleared)
        })?;
        lock(&self.printers).network_status.remove(id);
        tracing::info!(printer = %id, "network printer removed");
        if cleared_default {
            self.emit(Event::Settings {
                settings: self.settings(),
            });
        }
        self.publish_printers();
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
    use crate::model::CommandLanguage;

    use super::*;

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
            };
            assert!(normalize_profile(profile).is_err(), "{dpi} {encoding}");
        }
    }

    #[test]
    fn addresses_bracket_ipv6() {
        let mut printer = NetworkPrinterConfig {
            id: "net-0123456789ab".to_owned(),
            name: "x".to_owned(),
            host: "fe80::1".to_owned(),
            port: 9100,
            profile: PrinterProfile::default(),
        };
        assert_eq!(printer.address(), "[fe80::1]:9100");
        printer.host = "printer.lan".to_owned();
        assert_eq!(printer.address(), "printer.lan:9100");
        assert!(printer.validate().is_ok());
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

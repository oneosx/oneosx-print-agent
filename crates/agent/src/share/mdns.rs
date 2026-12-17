//! Multicast DNS advertisement of shared printers (`_ipp._tcp` with the
//! AirPrint `_universal` subtype), per the Bonjour Printing specification.
//!
//! `mdns-sd` registers one subtype per service; `_universal` is the one
//! iOS and macOS browse for, while Mopria and IPP Everywhere clients browse
//! `_ipp._tcp` itself.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[cfg(not(test))]
use mdns_sd::{ServiceDaemon, ServiceInfo};

/// Service type with the AirPrint subtype.
#[cfg_attr(test, allow(dead_code))]
const SERVICE_TYPE: &str = "_universal._sub._ipp._tcp.local.";
/// TTL of the PTR and TXT records: a crashed agent's printers disappear
/// from clients within two minutes.
#[cfg_attr(test, allow(dead_code))]
const RECORD_TTL: u32 = 120;
/// Upper bound for withdrawing every service on shutdown.
const WITHDRAW_TIMEOUT: Duration = Duration::from_millis(900);

/// One shared printer as advertised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Advert {
    /// Instance name, at most 63 bytes.
    pub instance: String,
    /// `<label>.local.`
    pub host: String,
    pub port: u16,
    pub txt: Vec<(&'static str, String)>,
}

/// The registered services, by printer id.
#[derive(Default)]
pub(crate) struct Advertiser {
    #[cfg(not(test))]
    daemon: Option<ServiceDaemon>,
    registered: BTreeMap<String, Registered>,
}

struct Registered {
    advert: Advert,
    #[cfg_attr(test, allow(dead_code))]
    fullname: String,
}

impl Advertiser {
    /// What is currently advertised, by printer id.
    #[cfg(test)]
    pub(crate) fn adverts(&self) -> BTreeMap<String, Advert> {
        self.registered
            .iter()
            .map(|(id, registered)| (id.clone(), registered.advert.clone()))
            .collect()
    }

    /// Registers, updates and withdraws services to match `wanted`. Does
    /// not wait for the network.
    pub(crate) fn apply(&mut self, wanted: BTreeMap<String, Advert>) {
        let gone: Vec<String> = self
            .registered
            .keys()
            .filter(|id| !wanted.contains_key(*id))
            .cloned()
            .collect();
        for id in gone {
            if let Some(registered) = self.registered.remove(&id) {
                self.unregister(&registered);
                tracing::info!(printer = %id, "shared printer withdrawn from the LAN");
            }
        }
        for (id, advert) in wanted {
            if let Some(current) = self.registered.get(&id) {
                if current.advert == advert {
                    continue;
                }
                if current.advert.instance != advert.instance
                    && let Some(old) = self.registered.remove(&id)
                {
                    self.unregister(&old);
                }
            }
            if let Some(fullname) = self.register(&advert) {
                tracing::info!(printer = %id, instance = %advert.instance, port = advert.port, "shared printer advertised on the LAN");
                self.registered.insert(id, Registered { advert, fullname });
            }
        }
    }

    /// Withdraws every service and stops the responder, waiting at most
    /// about a second for the goodbye packets. Blocking.
    pub(crate) fn withdraw(&mut self) {
        let deadline = Instant::now() + WITHDRAW_TIMEOUT;
        let registered = std::mem::take(&mut self.registered);
        #[cfg(not(test))]
        {
            let Some(daemon) = self.daemon.take() else {
                return;
            };
            let pending: Vec<_> = registered
                .values()
                .filter_map(|r| daemon.unregister(&r.fullname).ok())
                .collect();
            for receiver in pending {
                let left = deadline.saturating_duration_since(Instant::now());
                let _ = receiver.recv_timeout(left);
            }
            if let Ok(stopped) = daemon.shutdown() {
                let left = deadline.saturating_duration_since(Instant::now());
                let _ = stopped.recv_timeout(left);
            }
        }
        #[cfg(test)]
        let _ = deadline;
        if !registered.is_empty() {
            tracing::info!(
                printers = registered.len(),
                "shared printers withdrawn from the LAN"
            );
        }
    }

    #[cfg(not(test))]
    fn register(&mut self, advert: &Advert) -> Option<String> {
        if self.daemon.is_none() {
            match ServiceDaemon::new() {
                Ok(daemon) => self.daemon = Some(daemon),
                Err(err) => {
                    tracing::warn!(error = %err, "multicast DNS is not available; shared printers are not advertised");
                    return None;
                }
            }
        }
        let daemon = self.daemon.as_ref()?;
        let info = ServiceInfo::new(
            SERVICE_TYPE,
            &advert.instance,
            &advert.host,
            "",
            advert.port,
            &advert.txt[..],
        )
        .map(ServiceInfo::enable_addr_auto)
        .and_then(|mut info| {
            info.set_other_ttl(RECORD_TTL)?;
            info.set_host_ttl(RECORD_TTL)?;
            Ok(info)
        });
        let info = match info {
            Ok(info) => info,
            Err(err) => {
                tracing::warn!(instance = %advert.instance, error = %err, "cannot describe the shared printer for multicast DNS");
                return None;
            }
        };
        let fullname = info.get_fullname().to_owned();
        match daemon.register(info) {
            Ok(()) => Some(fullname),
            Err(err) => {
                tracing::warn!(instance = %advert.instance, error = %err, "cannot advertise the shared printer");
                None
            }
        }
    }

    /// Tests never touch the network: services are only recorded.
    #[cfg(test)]
    fn register(&mut self, advert: &Advert) -> Option<String> {
        Some(advert.instance.clone())
    }

    fn unregister(&self, registered: &Registered) {
        #[cfg(not(test))]
        if let Some(daemon) = &self.daemon
            && let Err(err) = daemon.unregister(&registered.fullname)
        {
            tracing::warn!(instance = %registered.advert.instance, error = %err, "cannot withdraw the shared printer");
        }
        #[cfg(test)]
        let _ = registered;
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        self.withdraw();
    }
}

/// `name` cut to at most `max` bytes on a character boundary.
pub(crate) fn truncate(name: &str, max: usize) -> &str {
    if name.len() <= max {
        return name;
    }
    let mut end = max;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

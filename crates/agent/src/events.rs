//! Events broadcast to the desktop shell (and, filtered, to SSE clients).

use serde::Serialize;

use crate::access::{ApprovedOrigin, Device, OriginRequest};
use crate::agent::{ServiceStatus, Settings};
use crate::bluetooth::BluetoothStatus;
use crate::design::DesignRequest;
use crate::job::JobRecord;
use crate::printers::Printer;
use crate::update::UpdateStatus;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Event {
    /// A job was created or changed state.
    Job {
        job: JobRecord,
    },
    /// The printer list or a printer's status changed. Includes addresses.
    Printers {
        printers: Vec<Printer>,
    },
    Service {
        service: ServiceStatus,
    },
    /// A page asks to be approved; the shell should show the prompt.
    OriginRequested {
        request: OriginRequest,
    },
    /// The request was answered or timed out.
    OriginRequestResolved {
        id: String,
    },
    Devices {
        devices: Vec<Device>,
    },
    Origins {
        origins: Vec<ApprovedOrigin>,
    },
    Settings {
        settings: Settings,
    },
    /// Bluetooth access changed state (off, starting, advertising with a
    /// client count, unavailable).
    Bluetooth {
        bluetooth: BluetoothStatus,
    },
    /// An update check found a different answer than the last one.
    Update {
        update: UpdateStatus,
    },
    /// A web page asks the user to design a template; the shell should
    /// show the designer.
    DesignRequested {
        request: DesignRequest,
    },
    /// The design request ended (saved, canceled, timed out or the page
    /// went away).
    DesignEnded {
        id: String,
    },
    /// The virtual RAW port list or a port's state changed.
    RawPorts {
        ports: Vec<crate::raw_port::RawPort>,
    },
    /// The cloud relay settings or connection state changed.
    Relay {
        relay: crate::relay::RelayInfo,
    },
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn events_are_tagged_by_type() {
        assert_eq!(
            serde_json::to_value(Event::OriginRequestResolved {
                id: "req_1".to_owned()
            })
            .unwrap(),
            json!({"type": "originRequestResolved", "id": "req_1"})
        );
        assert_eq!(
            serde_json::to_value(Event::Settings {
                settings: Settings {
                    lan_enabled: true,
                    bluetooth_enabled: false,
                    default_printer: None,
                    language: Some(crate::model::UiLanguage::ZhCn),
                    update_check: true,
                }
            })
            .unwrap(),
            json!({"type": "settings", "settings": {"lanEnabled": true, "bluetoothEnabled": false, "defaultPrinter": null, "language": "zh-CN", "updateCheck": true}})
        );
        assert_eq!(
            serde_json::to_value(Event::Bluetooth {
                bluetooth: BluetoothStatus::Advertising {
                    name: "oneosx-1a2b".to_owned(),
                    clients: 1
                }
            })
            .unwrap(),
            json!({"type": "bluetooth", "bluetooth": {"state": "advertising", "name": "oneosx-1a2b", "clients": 1}})
        );
    }
}

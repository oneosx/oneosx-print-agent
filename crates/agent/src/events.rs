//! Events broadcast to the desktop shell (and, filtered, to SSE clients).

use serde::Serialize;

use crate::access::{ApprovedOrigin, Device, OriginRequest};
use crate::agent::{ServiceStatus, Settings};
use crate::job::JobRecord;
use crate::printers::Printer;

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
                    default_printer: None
                }
            })
            .unwrap(),
            json!({"type": "settings", "settings": {"lanEnabled": true, "defaultPrinter": null}})
        );
    }
}

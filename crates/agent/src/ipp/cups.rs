//! CUPS scheduler operations: `CUPS-Get-Printers`, `CUPS-Get-Default` and
//! raw `Print-Job`. Everything else (capabilities, documents, job state) is
//! plain IPP on `ipp://localhost/printers/<queue>`.

use super::codec::{Attribute, Message, Value, group};
use super::printer::PrinterAttributes;
use super::{
    IPP_2_0, IppTarget, STATUS_NOT_FOUND, check_status, exchange, http, print_bytes, request,
    requested,
};
use crate::error::AgentError;
use crate::model::{PrinterState, PrinterStatus, StatusDetail};

const OP_CUPS_GET_DEFAULT: u16 = 0x4001;
const OP_CUPS_GET_PRINTERS: u16 = 0x4002;

/// Bytes CUPS passes to the device unchanged, without filters.
const CUPS_RAW: &str = "application/vnd.cups-raw";

/// A print queue as `CUPS-Get-Printers` reports it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Queue {
    /// Queue name (`printer-name`).
    pub name: String,
    /// `printer-info`, the description people chose.
    pub info: Option<String>,
    /// `printer-make-and-model`.
    pub model: Option<String>,
    /// `device-uri` without credentials.
    pub device: Option<String>,
    pub status: PrinterStatus,
}

/// Every queue. `server` addresses the scheduler (path `/`).
/// Errors: `connect_failed`, `connect_timeout`, `ipp_rejected`.
pub(crate) fn printers(server: &IppTarget) -> Result<Vec<Queue>, AgentError> {
    let response = scheduler_request(
        server,
        OP_CUPS_GET_PRINTERS,
        &[
            "printer-name",
            "printer-info",
            "printer-make-and-model",
            "printer-state",
            "printer-state-reasons",
            "printer-is-accepting-jobs",
            "queued-job-count",
            "device-uri",
        ],
    )?;
    // CUPS answers not-found when no queue exists.
    if response.code == STATUS_NOT_FOUND {
        return Ok(Vec::new());
    }
    check_status(&response)?;
    Ok(response
        .groups
        .iter()
        .filter(|g| g.tag == group::PRINTER)
        .filter_map(|g| queue(&g.attributes))
        .collect())
}

/// The scheduler's default queue, if one is set.
/// Errors: `connect_failed`, `connect_timeout`, `ipp_rejected`.
pub(crate) fn default_printer(server: &IppTarget) -> Result<Option<String>, AgentError> {
    let response = scheduler_request(server, OP_CUPS_GET_DEFAULT, &["printer-name"])?;
    if response.code == STATUS_NOT_FOUND {
        return Ok(None);
    }
    check_status(&response)?;
    Ok(response
        .attribute(group::PRINTER, "printer-name")
        .and_then(|a| a.values.first())
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_owned))
}

/// Sends `data` as `application/vnd.cups-raw`: CUPS hands the bytes to the
/// device unchanged. Returns the job id.
/// Errors: `connect_failed`, `connect_timeout`, `ipp_rejected`,
/// `write_failed`.
pub(crate) fn print_raw(
    target: &IppTarget,
    document_name: &str,
    data: &[u8],
) -> Result<u32, AgentError> {
    print_bytes(target, document_name, CUPS_RAW, data)
}

/// A scheduler operation: no `printer-uri`, IPP/2.0 (every CUPS version
/// since 1.5 speaks it).
fn scheduler_request(
    server: &IppTarget,
    operation: u16,
    attributes: &[&str],
) -> Result<Message, AgentError> {
    let mut message = request(server, IPP_2_0, operation, |operation| {
        operation.push(requested(attributes));
    });
    message.groups[0]
        .attributes
        .retain(|a| a.name != "printer-uri");
    let (response, _) = exchange(
        server,
        http::REQUEST_TIMEOUT,
        &message,
        http::Body::Bytes(&[]),
    )?;
    Ok(response)
}

fn queue(attributes: &[Attribute]) -> Option<Queue> {
    let get = |name: &str| attributes.iter().find(|a| a.name == name);
    let text = |name: &str| {
        get(name)
            .and_then(|a| a.values.first())
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let name = text("printer-name")?;
    let printer = PrinterAttributes::from_group(attributes);
    let mut status = printer.status();
    let accepting = get("printer-is-accepting-jobs")
        .and_then(|a| a.values.first())
        .is_none_or(|v| *v != Value::Boolean(false));
    // A queue that rejects jobs fails every submission.
    if !accepting
        && matches!(
            status.state,
            PrinterState::Ready | PrinterState::Busy | PrinterState::Unknown
        )
    {
        status.state = PrinterState::Paused;
        status.details.push(StatusDetail::NotAvailable);
    }
    status.spooler_jobs = get("queued-job-count")
        .and_then(|a| a.values.first())
        .and_then(Value::as_int)
        .and_then(|n| u32::try_from(n).ok());
    Some(Queue {
        name,
        info: text("printer-info"),
        model: printer.model,
        device: text("device-uri").map(|uri| without_credentials(&uri)),
        status,
    })
}

/// `scheme://user:password@host/path` → `scheme://host/path`.
fn without_credentials(uri: &str) -> String {
    let Some((scheme, rest)) = uri.split_once("://") else {
        return uri.to_owned();
    };
    let authority_end = rest.find('/').unwrap_or(rest.len());
    match rest[..authority_end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => uri.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_credentials_from_device_uris() {
        assert_eq!(
            without_credentials("smb://alice:secret@server/share"),
            "smb://server/share"
        );
        assert_eq!(
            without_credentials("ipp://printer.local:631/ipp/print?x=a@b"),
            "ipp://printer.local:631/ipp/print?x=a@b"
        );
        assert_eq!(
            without_credentials("usb://HP/LaserJet?serial=1"),
            "usb://HP/LaserJet?serial=1"
        );
        assert_eq!(without_credentials("file:///dev/null"), "file:///dev/null");
    }
}

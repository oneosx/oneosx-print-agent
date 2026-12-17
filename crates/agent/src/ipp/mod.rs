//! IPP/IPPS client for driverless network printers (IPP Everywhere,
//! AirPrint, Mopria). Blocking; call from a blocking thread.

use crate::error::AgentError;
use crate::model::{Capabilities, PrinterStatus};
use crate::system::{Document, DocumentSettings, SpoolerJob};

/// Where an IPP printer lives. `tls` selects `ipps` (IPP over HTTPS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IppTarget {
    pub host: String,
    pub port: u16,
    /// Resource path, e.g. `/ipp/print`.
    pub path: String,
    pub tls: bool,
    /// Lowercase hex SHA-256 of the printer certificate (DER) pinned when
    /// the printer was added; `None` before the first contact.
    pub pin: Option<String>,
}

/// What `Get-Printer-Attributes` told us.
#[derive(Debug, Clone, PartialEq)]
pub struct IppPrinterInfo {
    pub name: Option<String>,
    pub model: Option<String>,
    pub status: PrinterStatus,
    pub capabilities: Capabilities,
    /// MIME types from `document-format-supported`.
    pub formats: Vec<String>,
    /// Certificate pin observed on this connection (ipps only).
    pub pin: Option<String>,
}

/// Errors: `connect_failed`, `connect_timeout`, `tls_pin_mismatch`,
/// `ipp_rejected`.
pub fn probe(target: &IppTarget) -> Result<IppPrinterInfo, AgentError> {
    let _ = target;
    todo!("implemented by the IPP slice")
}

/// Sends a document with `Print-Job`, choosing the best format the printer
/// accepts (PDF, JPEG, PWG raster). Returns the IPP job id and the pages
/// sent per copy when known.
/// Errors: as `probe`, plus `unsupported_option`, `invalid_document`,
/// `invalid_page_range`, `too_many_pages`, `render_failed`, `write_failed`.
pub fn print_document(
    target: &IppTarget,
    document_name: &str,
    document: &Document,
    settings: &DocumentSettings,
) -> Result<(u32, Option<u32>), AgentError> {
    let _ = (target, document_name, document, settings);
    todo!("implemented by the IPP slice")
}

/// Sends bytes as `application/octet-stream` (the printer auto-detects the
/// language). Returns the IPP job id.
pub fn print_raw(target: &IppTarget, document_name: &str, data: &[u8]) -> Result<u32, AgentError> {
    let _ = (target, document_name, data);
    todo!("implemented by the IPP slice")
}

/// `Get-Job-Attributes`: pending/processing → `Present`, completed →
/// `Present { printed: true }`, canceled/aborted → `Ended`.
pub fn job_state(target: &IppTarget, job_id: u32) -> Result<SpoolerJob, AgentError> {
    let _ = (target, job_id);
    todo!("implemented by the IPP slice")
}

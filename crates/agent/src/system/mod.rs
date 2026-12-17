//! Printers installed in the operating system.

use std::ops::RangeInclusive;

use crate::error::AgentError;
use crate::model::{
    Capabilities, ColorMode, Duplex, Orientation, PrinterStatus, Scale, SpoolerJobStatus,
};

#[cfg(unix)]
mod cups;
#[cfg(windows)]
mod windows;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemPrinter {
    /// Name as the OS knows it (the CUPS queue name); unique among system
    /// printers, stable, used for ids and spooling.
    pub name: String,
    /// What people see: CUPS `printer-info`, else `name`.
    pub display_name: String,
    pub is_default: bool,
    pub status: PrinterStatus,
    pub driver: Option<String>,
    pub port: Option<String>,
}

/// Access to OS printers. Every method blocks; call from a blocking thread.
pub trait SystemPrinters: Send + Sync + 'static {
    /// All local and connected printers, with fresh status.
    /// Errors: `spooler_error`.
    fn list(&self) -> Result<Vec<SystemPrinter>, AgentError>;

    /// Sends `data` unchanged as one RAW document. Returns the spooler job id
    /// when the OS reports one.
    /// Errors: `printer_not_found`, `spooler_error`, `write_failed`.
    fn send_raw(
        &self,
        printer_name: &str,
        document_name: &str,
        data: &[u8],
    ) -> Result<Option<u32>, AgentError>;

    /// What the printer supports for documents. Errors: `printer_not_found`,
    /// `spooler_error`.
    fn capabilities(&self, printer_name: &str) -> Result<Capabilities, AgentError>;

    /// Renders and prints a document through the printer driver as one
    /// spooler job. `settings` were validated against [`Self::capabilities`].
    /// Errors: `printer_not_found`, `invalid_document`, `invalid_page_range`,
    /// `too_many_pages`, `unsupported_option`, `render_failed`,
    /// `spooler_error`.
    fn print_document(
        &self,
        printer_name: &str,
        document_name: &str,
        document: &Document,
        settings: &DocumentSettings,
    ) -> Result<DocumentOutcome, AgentError>;

    /// Where a submitted job is in the spooler. Errors: `spooler_error` (the
    /// caller retries on the next poll).
    fn job_state(&self, printer_name: &str, job_id: u32) -> Result<SpoolerJob, AgentError>;
}

/// A document ready for the driver. HTML is converted to PDF before it gets
/// here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Document {
    Pdf(Vec<u8>),
    /// PNG or JPEG; EXIF orientation is honoured.
    Image(Vec<u8>),
}

/// Print options resolved against the printer's capabilities.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentSettings {
    pub paper: PaperChoice,
    /// `None`: per page, from its aspect ratio.
    pub orientation: Option<Orientation>,
    pub duplex: Option<Duplex>,
    pub color: Option<ColorMode>,
    pub scale: Scale,
    /// 1-based, sorted, non-overlapping. `None`: every page.
    pub pages: Option<Vec<RangeInclusive<u32>>>,
    pub tray: Option<String>,
    /// 1..=100, collated.
    pub copies: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PaperChoice {
    DriverDefault,
    /// A paper id from the capabilities.
    Id(String),
    /// A custom size; only when the capabilities allow `custom_paper`.
    Custom {
        width_mm: f32,
        height_mm: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentOutcome {
    pub job_id: Option<u32>,
    /// Pages sent, per copy, when known (CUPS renders PDFs itself).
    pub pages: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpoolerJob {
    Present {
        status: Vec<SpoolerJobStatus>,
        /// The spooler marked it printed (kept only when the queue retains
        /// printed documents).
        printed: bool,
        /// Being deleted or already deleted.
        deleting: bool,
    },
    /// No longer in the queue.
    Gone,
    /// The printer ended the job without printing it (IPP `canceled` or
    /// `aborted`). `canceled` means a person or the printer canceled it.
    Ended { canceled: bool, message: String },
}

/// The backend for this platform: winspool on Windows, CUPS on macOS and
/// Linux.
pub fn platform_backend() -> Box<dyn SystemPrinters> {
    #[cfg(windows)]
    {
        Box::new(windows::Winspool)
    }
    #[cfg(unix)]
    {
        Box::new(cups::Cups::from_env())
    }
}

//! Printers installed in the operating system.

use crate::error::AgentError;
use crate::model::PrinterStatus;

#[cfg(not(windows))]
mod mock;
#[cfg(windows)]
mod windows;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemPrinter {
    /// Name as the OS knows it; unique among system printers.
    pub name: String,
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
}

/// The backend for this platform: winspool on Windows; elsewhere a mock that
/// writes each document to `<data_dir>/mock-prints/` for development.
pub fn platform_backend(data_dir: &std::path::Path) -> Box<dyn SystemPrinters> {
    #[cfg(windows)]
    {
        let _ = data_dir;
        Box::new(windows::Winspool)
    }
    #[cfg(not(windows))]
    {
        Box::new(mock::MockPrinters::new(data_dir.join("mock-prints")))
    }
}

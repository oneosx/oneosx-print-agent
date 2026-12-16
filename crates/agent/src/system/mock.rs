//! Development backend for macOS and Linux: one always-ready printer that
//! writes every document to a file instead of printing it.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use super::{SystemPrinter, SystemPrinters};
use crate::error::{AgentError, ErrorCode};
use crate::model::{PrinterState, PrinterStatus};

pub const MOCK_PRINTER_NAME: &str = "Mock Label Printer";

pub struct MockPrinters {
    dir: PathBuf,
}

impl MockPrinters {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }
}

impl SystemPrinters for MockPrinters {
    fn list(&self) -> Result<Vec<SystemPrinter>, AgentError> {
        Ok(vec![SystemPrinter {
            name: MOCK_PRINTER_NAME.to_owned(),
            is_default: true,
            status: PrinterStatus {
                state: PrinterState::Ready,
                details: Vec::new(),
                spooler_jobs: Some(0),
            },
            driver: Some("mock".to_owned()),
            port: Some(self.dir.display().to_string()),
        }])
    }

    fn send_raw(
        &self,
        printer_name: &str,
        _document_name: &str,
        data: &[u8],
    ) -> Result<Option<u32>, AgentError> {
        if printer_name != MOCK_PRINTER_NAME {
            return Err(AgentError::new(
                ErrorCode::PrinterNotFound,
                format!("no system printer named {printer_name:?}"),
            ));
        }
        let write_failed =
            |err: std::io::Error| AgentError::new(ErrorCode::WriteFailed, err.to_string());
        fs::create_dir_all(&self.dir).map_err(write_failed)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let path = self.dir.join(format!("{nanos}.prn"));
        fs::write(&path, data).map_err(write_failed)?;
        tracing::info!(path = %path.display(), bytes = data.len(), "mock printer wrote document");
        Ok(None)
    }
}

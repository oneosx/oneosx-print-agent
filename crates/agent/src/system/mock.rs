//! Development backend for macOS and Linux: one always-ready printer that
//! writes every document to a file instead of printing it, and reports each
//! job as printed a few seconds after it was submitted.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;

use super::{
    Document, DocumentOutcome, DocumentSettings, PaperChoice, SpoolerJob, SystemPrinter,
    SystemPrinters,
};
use crate::error::{AgentError, ErrorCode};
use crate::model::{Capabilities, Paper, PrinterState, PrinterStatus, SpoolerJobStatus, Tray};

pub const MOCK_PRINTER_NAME: &str = "Mock Label Printer";

/// How long a mock job "prints" before it leaves the queue.
const PRINT_DURATION: Duration = Duration::from_secs(3);

pub struct MockPrinters {
    dir: PathBuf,
    next_job: AtomicU32,
    submitted: Mutex<HashMap<u32, Instant>>,
}

impl MockPrinters {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            next_job: AtomicU32::new(1),
            submitted: Mutex::new(HashMap::new()),
        }
    }

    fn check_name(printer_name: &str) -> Result<(), AgentError> {
        if printer_name == MOCK_PRINTER_NAME {
            Ok(())
        } else {
            Err(AgentError::new(
                ErrorCode::PrinterNotFound,
                format!("no system printer named {printer_name:?}"),
            ))
        }
    }

    /// Writes `data` as `<nanos>.<ext>` and returns the path without
    /// extension, for companion files.
    fn write(&self, ext: &str, data: &[u8]) -> Result<PathBuf, AgentError> {
        let write_failed =
            |err: std::io::Error| AgentError::new(ErrorCode::WriteFailed, err.to_string());
        fs::create_dir_all(&self.dir).map_err(write_failed)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let stem = self.dir.join(nanos.to_string());
        let path = stem.with_extension(ext);
        fs::write(&path, data).map_err(write_failed)?;
        tracing::info!(path = %path.display(), bytes = data.len(), "mock printer wrote document");
        Ok(stem)
    }

    fn start_job(&self) -> u32 {
        let id = self.next_job.fetch_add(1, Ordering::Relaxed);
        self.submitted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, Instant::now());
        id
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
        Self::check_name(printer_name)?;
        self.write("prn", data)?;
        Ok(Some(self.start_job()))
    }

    fn capabilities(&self, printer_name: &str) -> Result<Capabilities, AgentError> {
        Self::check_name(printer_name)?;
        let paper = |id: &str, name: &str, width_mm: f32, height_mm: f32| Paper {
            id: id.to_owned(),
            name: name.to_owned(),
            width_mm,
            height_mm,
        };
        Ok(Capabilities {
            documents: true,
            papers: vec![
                paper("a4", "A4", 210.0, 297.0),
                paper("letter", "Letter", 215.9, 279.4),
                paper("label-100x150", "100 x 150 mm", 100.0, 150.0),
                paper("label-60x40", "60 x 40 mm", 60.0, 40.0),
            ],
            default_paper: Some("a4".to_owned()),
            custom_paper: true,
            trays: vec![Tray {
                id: "auto".to_owned(),
                name: "Automatic".to_owned(),
            }],
            duplex: true,
            color: true,
            dpi: Some(300),
        })
    }

    fn print_document(
        &self,
        printer_name: &str,
        document_name: &str,
        document: &Document,
        settings: &DocumentSettings,
    ) -> Result<DocumentOutcome, AgentError> {
        Self::check_name(printer_name)?;
        let (ext, data, pages) = match document {
            Document::Pdf(data) => ("pdf", data, count_pdf_pages(data)),
            Document::Image(data) if data.starts_with(b"\x89PNG") => ("png", data, 1),
            Document::Image(data) => ("jpg", data, 1),
        };
        if pages > crate::document::MAX_PAGES {
            return Err(AgentError::new(
                ErrorCode::TooManyPages,
                format!(
                    "the document has {pages} pages; at most {} are supported",
                    crate::document::MAX_PAGES
                ),
            ));
        }
        if let Some(ranges) = &settings.pages {
            let mut selected: u64 = 0;
            for range in ranges {
                let (start, end) = (*range.start(), (*range.end()).min(pages));
                if start == 0 || start > pages || end < start {
                    return Err(AgentError::new(
                        ErrorCode::InvalidPageRange,
                        format!(
                            "page range {start}-{} is outside the {pages}-page document",
                            range.end()
                        ),
                    ));
                }
                selected += u64::from(end - start + 1);
            }
            if selected > u64::from(crate::document::MAX_PAGES) {
                return Err(AgentError::new(
                    ErrorCode::TooManyPages,
                    format!(
                        "at most {} pages can be selected",
                        crate::document::MAX_PAGES
                    ),
                ));
            }
        }
        let stem = self.write(ext, data)?;
        write_settings(&stem, document_name, settings)?;
        Ok(DocumentOutcome {
            job_id: Some(self.start_job()),
            pages,
        })
    }

    fn job_state(&self, printer_name: &str, job_id: u32) -> Result<SpoolerJob, AgentError> {
        Self::check_name(printer_name)?;
        let submitted = self
            .submitted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&job_id)
            .copied();
        Ok(match submitted {
            Some(at) if at.elapsed() < PRINT_DURATION => SpoolerJob::Present {
                status: vec![SpoolerJobStatus::Printing],
                printed: false,
                deleting: false,
            },
            _ => SpoolerJob::Gone,
        })
    }
}

/// Counts page objects; good enough for a development mock.
fn count_pdf_pages(data: &[u8]) -> u32 {
    let needle = b"/Type /Page";
    let count = data
        .windows(needle.len() + 1)
        .filter(|w| w.starts_with(needle) && w[needle.len()] != b's')
        .count();
    u32::try_from(count.max(1)).unwrap_or(u32::MAX)
}

fn write_settings(
    stem: &Path,
    document_name: &str,
    settings: &DocumentSettings,
) -> Result<(), AgentError> {
    let paper = match &settings.paper {
        PaperChoice::DriverDefault => json!("default"),
        PaperChoice::Id(id) => json!(id),
        PaperChoice::Custom {
            width_mm,
            height_mm,
        } => json!({ "widthMm": width_mm, "heightMm": height_mm }),
    };
    let pages = settings.pages.as_ref().map(|ranges| {
        ranges
            .iter()
            .map(|r| json!([r.start(), r.end()]))
            .collect::<Vec<_>>()
    });
    let value = json!({
        "documentName": document_name,
        "paper": paper,
        "orientation": settings.orientation,
        "duplex": settings.duplex,
        "color": settings.color,
        "scale": settings.scale,
        "pages": pages,
        "tray": settings.tray,
        "copies": settings.copies,
    });
    let text = serde_json::to_string_pretty(&value)
        .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?;
    fs::write(stem.with_extension("json"), text)
        .map_err(|err| AgentError::new(ErrorCode::WriteFailed, err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_pages_but_not_the_pages_tree() {
        let pdf = b"%PDF-1.4 1 0 obj << /Type /Pages /Kids [2 0 R 3 0 R] >> \
                    2 0 obj << /Type /Page >> 3 0 obj << /Type /Page>>";
        assert_eq!(count_pdf_pages(pdf), 2);
    }

    #[test]
    fn jobs_print_then_leave_the_queue() {
        let dir = tempfile::tempdir().unwrap();
        let mock = MockPrinters::new(dir.path().to_path_buf());
        let job = mock
            .send_raw(MOCK_PRINTER_NAME, "x", b"data")
            .unwrap()
            .unwrap();
        assert!(matches!(
            mock.job_state(MOCK_PRINTER_NAME, job).unwrap(),
            SpoolerJob::Present { printed: false, .. }
        ));
        assert_eq!(
            mock.job_state(MOCK_PRINTER_NAME, job + 100).unwrap(),
            SpoolerJob::Gone
        );
    }
}

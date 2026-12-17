//! macOS and Linux backend: the local CUPS scheduler over IPP, through its
//! Unix domain socket when there is one, else `localhost:631`. CUPS filters
//! render PDF and images for the printer driver.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::{
    Document, DocumentOutcome, DocumentSettings, SpoolerJob, SystemPrinter, SystemPrinters,
};
use crate::error::{AgentError, ErrorCode};
use crate::ipp::{self, IppTarget, cups};
use crate::model::Capabilities;

const HOST: &str = "localhost";
const PORT: u16 = 631;

/// Where the scheduler listens when `CUPS_SERVER` names no socket.
#[cfg(target_os = "macos")]
const SOCKETS: &[&str] = &["/private/var/run/cupsd"];
#[cfg(not(target_os = "macos"))]
const SOCKETS: &[&str] = &["/run/cups/cups.sock", "/var/run/cups/cups.sock"];

/// `make-and-model` CUPS reports for queues without a driver: bytes go to
/// the device unchanged, so documents would print as their source.
const RAW_QUEUE_MODEL: &str = "Local Raw Printer";

pub struct Cups {
    /// `None`: found on every request, so a scheduler started later is
    /// picked up.
    socket: Option<PathBuf>,
    /// `requesting-user-name`.
    user: Option<String>,
}

impl Cups {
    /// Uses the current user's name for jobs.
    pub fn from_env() -> Self {
        Self {
            socket: None,
            user: ["USER", "LOGNAME"]
                .iter()
                .filter_map(std::env::var_os)
                .filter_map(|v| v.into_string().ok())
                .find(|v| !v.is_empty()),
        }
    }

    fn target(&self, path: String) -> IppTarget {
        IppTarget {
            host: HOST.to_owned(),
            port: PORT,
            path,
            tls: false,
            pin: None,
            socket: self.socket.clone().or_else(|| {
                find_socket(std::env::var_os("CUPS_SERVER"), |path| {
                    use std::os::unix::fs::FileTypeExt as _;
                    std::fs::metadata(path).is_ok_and(|m| m.file_type().is_socket())
                })
            }),
            user: self.user.clone(),
        }
    }

    fn server(&self) -> IppTarget {
        self.target("/".to_owned())
    }

    fn queue(&self, name: &str) -> IppTarget {
        self.target(format!("/printers/{}", encode_path_segment(name)))
    }
}

/// `CUPS_SERVER` when it is a socket path (CUPS takes any value starting
/// with `/` as one), else the first well-known socket that exists.
fn find_socket(
    cups_server: Option<OsString>,
    is_socket: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(server) = cups_server.map(PathBuf::from)
        && server.is_absolute()
    {
        return Some(server);
    }
    SOCKETS
        .iter()
        .map(Path::new)
        .find(|path| is_socket(path))
        .map(Path::to_path_buf)
}

/// Percent-encodes everything but RFC 3986 unreserved characters.
fn encode_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Scheduler failures are spooler errors; job and document errors keep
/// their code.
fn spooler(err: AgentError) -> AgentError {
    match err.code {
        ErrorCode::ConnectFailed | ErrorCode::ConnectTimeout | ErrorCode::IppRejected => {
            AgentError::new(ErrorCode::SpoolerError, format!("CUPS: {}", err.message))
        }
        _ => err,
    }
}

impl SystemPrinters for Cups {
    fn list(&self) -> Result<Vec<SystemPrinter>, AgentError> {
        let server = self.server();
        let queues = cups::printers(&server).map_err(spooler)?;
        if queues.is_empty() {
            return Ok(Vec::new());
        }
        let default = cups::default_printer(&server).map_err(spooler)?;
        Ok(queues
            .into_iter()
            .map(|queue| SystemPrinter {
                is_default: default.as_deref() == Some(queue.name.as_str()),
                display_name: queue.info.unwrap_or_else(|| queue.name.clone()),
                name: queue.name,
                status: queue.status,
                driver: queue.model,
                port: queue.device,
            })
            .collect())
    }

    fn send_raw(
        &self,
        printer_name: &str,
        document_name: &str,
        data: &[u8],
    ) -> Result<Option<u32>, AgentError> {
        cups::print_raw(&self.queue(printer_name), document_name, data)
            .map(Some)
            .map_err(spooler)
    }

    fn capabilities(&self, printer_name: &str) -> Result<Capabilities, AgentError> {
        let info = ipp::probe(&self.queue(printer_name)).map_err(spooler)?;
        let mut capabilities = info.capabilities;
        if info.model.as_deref() == Some(RAW_QUEUE_MODEL) {
            capabilities.documents = false;
        }
        Ok(capabilities)
    }

    fn print_document(
        &self,
        printer_name: &str,
        document_name: &str,
        document: &Document,
        settings: &DocumentSettings,
    ) -> Result<DocumentOutcome, AgentError> {
        let (job_id, pages) =
            ipp::print_document(&self.queue(printer_name), document_name, document, settings)
                .map_err(spooler)?;
        Ok(DocumentOutcome {
            job_id: Some(job_id),
            pages,
        })
    }

    fn job_state(&self, printer_name: &str, job_id: u32) -> Result<SpoolerJob, AgentError> {
        ipp::job_state(&self.queue(printer_name), job_id).map_err(spooler)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipp::tests::{CupsCall, FakeCups};
    use crate::model::{PrinterState, Scale};
    use crate::system::PaperChoice;

    fn backend(fake: &FakeCups) -> Cups {
        Cups {
            socket: Some(fake.socket.clone()),
            user: Some("alice".to_owned()),
        }
    }

    fn settings() -> DocumentSettings {
        DocumentSettings {
            paper: PaperChoice::DriverDefault,
            orientation: None,
            duplex: None,
            color: None,
            scale: Scale::Actual,
            pages: None,
            tray: None,
            copies: 1,
        }
    }

    fn job(call: &CupsCall, name: &str) -> Option<String> {
        call.job
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
    }

    #[test]
    fn lists_queues_with_display_names() {
        let fake = FakeCups::start();
        let printers = backend(&fake).list().unwrap();
        let summary: Vec<(&str, &str, bool, PrinterState)> = printers
            .iter()
            .map(|p| {
                (
                    p.name.as_str(),
                    p.display_name.as_str(),
                    p.is_default,
                    p.status.state,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("Office_A4", "办公室 A4", true, PrinterState::Ready),
                ("Label_Raw", "Label_Raw", false, PrinterState::Paused),
            ]
        );
        assert_eq!(printers[0].driver.as_deref(), Some("HP LaserJet M404"));
        assert_eq!(
            printers[0].port.as_deref(),
            Some("ipp://10.0.0.5/ipp/print"),
            "no credentials"
        );
    }

    #[test]
    fn no_queues_is_an_empty_list() {
        let fake = FakeCups::start_with(false);
        assert!(backend(&fake).list().unwrap().is_empty());
        assert_eq!(fake.calls().len(), 1, "no default asked for");
    }

    #[test]
    fn raw_jobs_bypass_cups_filters() {
        let fake = FakeCups::start();
        let job_id = backend(&fake)
            .send_raw("Office_A4", "label", b"SIZE 60 mm,40 mm\r\n")
            .unwrap();
        assert_eq!(job_id, Some(7));
        let call = &fake.calls()[0];
        assert_eq!(call.resource, "/printers/Office_A4");
        assert_eq!(
            call.printer_uri.as_deref(),
            Some("ipp://localhost:631/printers/Office_A4")
        );
        assert_eq!(call.format.as_deref(), Some("application/vnd.cups-raw"));
        assert_eq!(call.user.as_deref(), Some("alice"));
        assert_eq!(call.document, b"SIZE 60 mm,40 mm\r\n");
    }

    #[test]
    fn documents_go_to_cups_as_is_with_options() {
        let fake = FakeCups::start();
        let pdf = crate::document::test_page_pdf();
        let mut settings = settings();
        settings.paper = PaperChoice::Id("iso_a4_210x297mm".to_owned());
        settings.orientation = Some(crate::model::Orientation::Landscape);
        settings.scale = Scale::Fit;
        settings.pages = Some(vec![2..=3, 5..=5]);
        settings.copies = 2;
        let outcome = backend(&fake)
            .print_document(
                "Office_A4",
                "A4 报表",
                &Document::Pdf(pdf.clone()),
                &settings,
            )
            .unwrap();
        assert_eq!(
            outcome,
            DocumentOutcome {
                job_id: Some(7),
                pages: None
            }
        );
        let calls = fake.calls();
        let print = calls.last().unwrap();
        assert_eq!(print.format.as_deref(), Some("application/pdf"));
        assert_eq!(print.document, pdf);
        assert_eq!(job(print, "copies").as_deref(), Some("[Integer(2)]"));
        assert_eq!(
            job(print, "multiple-document-handling").as_deref(),
            Some("[Keyword(\"separate-documents-collated-copies\")]")
        );
        assert_eq!(
            job(print, "media").as_deref(),
            Some("[Keyword(\"iso_a4_210x297mm\")]")
        );
        assert_eq!(
            job(print, "orientation-requested").as_deref(),
            Some("[Enum(4)]")
        );
        assert_eq!(
            job(print, "print-scaling").as_deref(),
            Some("[Keyword(\"fit\")]")
        );
        assert_eq!(
            job(print, "page-ranges").as_deref(),
            Some("[Range { lower: 2, upper: 3 }, Range { lower: 5, upper: 5 }]")
        );
    }

    #[test]
    fn png_goes_as_png() {
        let fake = FakeCups::start();
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        backend(&fake)
            .print_document(
                "Office_A4",
                "photo",
                &Document::Image(png.clone()),
                &settings(),
            )
            .unwrap();
        let print = fake.calls().pop().unwrap();
        assert_eq!(print.format.as_deref(), Some("image/png"));
        assert_eq!(print.document, png);
    }

    #[test]
    fn capabilities_come_from_the_queue() {
        let fake = FakeCups::start();
        let cups = backend(&fake);
        let office = cups.capabilities("Office_A4").unwrap();
        assert!(office.documents);
        assert_eq!(office.default_paper.as_deref(), Some("iso_a4_210x297mm"));
        let raw = cups.capabilities("Label_Raw").unwrap();
        assert!(!raw.documents, "raw queues would print PDF source");
        let err = cups.capabilities("Gone").unwrap_err();
        assert_eq!(err.code, ErrorCode::SpoolerError);
    }

    #[test]
    fn job_state_tracks_cups_jobs() {
        let fake = FakeCups::start();
        let cups = backend(&fake);
        assert_eq!(
            cups.job_state("Office_A4", 7).unwrap(),
            SpoolerJob::Present {
                status: Vec::new(),
                printed: true,
                deleting: false
            }
        );
        assert_eq!(cups.job_state("Office_A4", 8).unwrap(), SpoolerJob::Gone);
    }

    #[test]
    fn unreachable_scheduler_is_a_spooler_error() {
        let dir = tempfile::tempdir().unwrap();
        let cups = Cups {
            socket: Some(dir.path().join("cups.sock")),
            user: None,
        };
        assert_eq!(cups.list().unwrap_err().code, ErrorCode::SpoolerError);
    }

    #[test]
    fn finds_the_socket() {
        let first = Path::new(SOCKETS[0]);
        assert_eq!(
            find_socket(Some("/tmp/cups.sock".into()), |_| false).as_deref(),
            Some(Path::new("/tmp/cups.sock"))
        );
        assert_eq!(
            find_socket(Some("print.example:631".into()), |p| p == first).as_deref(),
            Some(first),
            "a host name in CUPS_SERVER is not a socket"
        );
        assert_eq!(find_socket(None, |_| false), None, "falls back to TCP");
    }

    #[test]
    fn encodes_queue_names() {
        assert_eq!(encode_path_segment("Office_A4-2.x~"), "Office_A4-2.x~");
        assert_eq!(encode_path_segment("a b%c?"), "a%20b%25c%3F");
        assert_eq!(encode_path_segment("混"), "%E6%B7%B7");
    }
}

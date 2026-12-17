//! End-to-end tests against a fake IPP printer on a local TcpListener (HTTP
//! and HTTPS) or a Unix domain socket (a fake CUPS scheduler), plus document
//! planning without a network.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use super::codec::{Attribute, Group, Message, Value, group};
use super::http::{Body, Connection};
use super::printer::PrinterAttributes;
use super::*;
use crate::model::{PrinterState, Scale};

// ---------------------------------------------------------------------------
// Fake printer
// ---------------------------------------------------------------------------

enum Reply {
    Ipp(Message),
    /// A complete HTTP response.
    Raw(Vec<u8>),
}

type Handler = dyn Fn(&Message) -> Reply + Send + Sync;

#[derive(Debug, Clone)]
struct Received {
    head: String,
    message: Message,
    document: Vec<u8>,
}

struct FakePrinter {
    port: u16,
    received: Arc<Mutex<Vec<Received>>>,
    tls: bool,
    /// DER of the server certificate (TLS only).
    cert: Vec<u8>,
}

impl FakePrinter {
    fn start(handler: impl Fn(&Message) -> Reply + Send + Sync + 'static) -> Self {
        Self::spawn(Arc::new(handler), None)
    }

    fn start_tls(handler: impl Fn(&Message) -> Reply + Send + Sync + 'static) -> Self {
        Self::start_tls_with(handler, rustls::DEFAULT_VERSIONS)
    }

    fn start_tls_with(
        handler: impl Fn(&Message) -> Reply + Send + Sync + 'static,
        versions: &[&'static rustls::SupportedProtocolVersion],
    ) -> Self {
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["printer.local".to_owned()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let der = cert.der().to_vec();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(tls::ring_provider()))
            .with_protocol_versions(versions)
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
            )
            .unwrap();
        let mut printer = Self::spawn(Arc::new(handler), Some(Arc::new(config)));
        printer.cert = der;
        printer
    }

    /// Serves plain HTTP on a Unix domain socket at `path`.
    #[cfg(unix)]
    fn start_unix(
        path: &std::path::Path,
        handler: impl Fn(&Message) -> Reply + Send + Sync + 'static,
    ) -> Self {
        let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
        let handler: Arc<Handler> = Arc::new(handler);
        let received = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&received);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let handler = Arc::clone(&handler);
                let log = Arc::clone(&log);
                thread::spawn(move || {
                    let _ = serve(stream, &*handler, &log);
                });
            }
        });
        FakePrinter {
            port: 0,
            received,
            tls: false,
            cert: Vec::new(),
        }
    }

    fn spawn(handler: Arc<Handler>, tls: Option<Arc<rustls::ServerConfig>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let received = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&received);
        let is_tls = tls.is_some();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let handler = Arc::clone(&handler);
                let log = Arc::clone(&log);
                let tls = tls.clone();
                thread::spawn(move || {
                    let _ = match tls {
                        Some(config) => serve_tls(stream, config, &*handler, &log),
                        None => serve(stream, &*handler, &log),
                    };
                });
            }
        });
        FakePrinter {
            port,
            received,
            tls: is_tls,
            cert: Vec::new(),
        }
    }

    fn target(&self) -> IppTarget {
        IppTarget {
            host: "127.0.0.1".to_owned(),
            port: self.port,
            path: "/ipp/print".to_owned(),
            tls: self.tls,
            pin: None,
            socket: None,
            user: None,
        }
    }

    fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }
}

fn serve_tls(
    tcp: TcpStream,
    config: Arc<rustls::ServerConfig>,
    handler: &Handler,
    log: &Mutex<Vec<Received>>,
) -> io::Result<()> {
    let connection = rustls::ServerConnection::new(config).map_err(io::Error::other)?;
    let mut stream = rustls::StreamOwned::new(connection, tcp);
    serve(&mut stream, handler, log)?;
    stream.conn.send_close_notify();
    stream.flush()
}

fn serve<S: Read + Write>(
    stream: S,
    handler: &Handler,
    log: &Mutex<Vec<Received>>,
) -> io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if line == "\r\n" {
            break;
        }
        head.push_str(&line);
    }
    let lower = head.to_ascii_lowercase();
    let body = if lower.contains("transfer-encoding: chunked") {
        let mut body = Vec::new();
        loop {
            let mut size = String::new();
            if reader.read_line(&mut size)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let size = usize::from_str_radix(size.trim(), 16).map_err(io::Error::other)?;
            let mut chunk = vec![0; size + 2];
            reader.read_exact(&mut chunk)?;
            if size == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..size]);
        }
        body
    } else {
        let length: usize = lower
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse().ok())
            .ok_or_else(|| io::Error::other("no content-length"))?;
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        body
    };
    let (message, offset) = Message::decode(&body).map_err(|e| io::Error::other(e.0))?;
    log.lock().unwrap().push(Received {
        head,
        message: message.clone(),
        document: body[offset..].to_vec(),
    });
    let reply = match handler(&message) {
        Reply::Ipp(response) => {
            let bytes = response.encode().unwrap();
            let mut reply = format!(
                "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
                bytes.len()
            )
            .into_bytes();
            reply.extend_from_slice(&bytes);
            reply.extend_from_slice(b"\r\n0\r\n\r\n");
            reply
        }
        Reply::Raw(raw) => raw,
    };
    let stream = reader.get_mut();
    stream.write_all(&reply)?;
    stream.flush()
}

fn response(request: &Message, status: u16, groups: Vec<Group>) -> Message {
    let mut all = vec![Group {
        tag: group::OPERATION,
        attributes: vec![
            Attribute::new("attributes-charset", Value::Charset("utf-8".into())),
            Attribute::new(
                "attributes-natural-language",
                Value::NaturalLanguage("en".into()),
            ),
        ],
    }];
    all.extend(groups);
    Message {
        version: request.version,
        code: status,
        request_id: request.request_id,
        groups: all,
    }
}

fn kw(s: &str) -> Value {
    Value::Keyword(s.to_owned())
}

fn mime(s: &str) -> Value {
    Value::MimeType(s.to_owned())
}

/// A typical IPP Everywhere office printer, with extra attributes.
fn printer_attributes_with(formats: &[&str], extra: Vec<Attribute>) -> Message {
    let mut message = printer::tests::office_printer();
    let attributes = &mut message.groups[0].attributes;
    attributes.retain(|a| a.name != "document-format-supported");
    attributes.push(Attribute::with_values(
        "document-format-supported",
        formats.iter().map(|f| mime(f)).collect(),
    ));
    for attribute in extra {
        attributes.retain(|a| a.name != attribute.name);
        attributes.push(attribute);
    }
    message
}

/// Handler answering Get-Printer-Attributes with `printer` and Print-Job
/// with job 42.
fn printer_handler(printer: Message) -> impl Fn(&Message) -> Reply + Send + Sync + 'static {
    move |request| match request.code {
        OP_GET_PRINTER_ATTRIBUTES => Reply::Ipp(response(request, 0, printer.groups.clone())),
        OP_PRINT_JOB => Reply::Ipp(response(
            request,
            0,
            vec![Group {
                tag: group::JOB,
                attributes: vec![
                    Attribute::new("job-id", Value::Integer(42)),
                    Attribute::new("job-state", Value::Enum(3)),
                ],
            }],
        )),
        _ => Reply::Ipp(response(request, 0x0501, Vec::new())),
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

fn job_attribute<'a>(message: &'a Message, name: &str) -> Option<&'a [Value]> {
    message
        .attribute(group::JOB, name)
        .map(|a| a.values.as_slice())
}

fn operation_string(message: &Message, name: &str) -> Option<String> {
    message
        .attribute(group::OPERATION, name)
        .and_then(|a| a.values.first())
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let image = image::RgbImage::from_pixel(width, height, image::Rgb([0, 0, 0]));
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

// ---------------------------------------------------------------------------
// probe
// ---------------------------------------------------------------------------

#[test]
fn probe_reads_and_maps_printer_attributes() {
    let printer = FakePrinter::start(printer_handler(printer_attributes_with(
        &["application/pdf", "image/pwg-raster"],
        Vec::new(),
    )));
    let info = probe(&printer.target()).unwrap();
    assert_eq!(info.name.as_deref(), Some("Office"));
    assert_eq!(info.model.as_deref(), Some("HP LaserJet M404"));
    assert_eq!(info.status.state, PrinterState::Ready);
    assert_eq!(info.formats, ["application/pdf", "image/pwg-raster"]);
    assert_eq!(info.capabilities.papers[0].id, "iso_a4_210x297mm");
    assert_eq!(info.pin, None);

    let received = printer.received();
    assert_eq!(received.len(), 1);
    let request = &received[0];
    assert!(request.head.starts_with("POST /ipp/print HTTP/1.1\r\n"));
    let head = request.head.to_ascii_lowercase();
    assert!(head.contains(&format!("host: 127.0.0.1:{}\r\n", printer.port)));
    assert!(head.contains("content-type: application/ipp\r\n"));
    assert_eq!(request.message.version, (2, 0));
    assert_eq!(request.message.code, OP_GET_PRINTER_ATTRIBUTES);
    let operation = &request.message.groups[0];
    let names: Vec<&str> = operation
        .attributes
        .iter()
        .map(|a| a.name.as_str())
        .collect();
    assert_eq!(
        &names[..3],
        [
            "attributes-charset",
            "attributes-natural-language",
            "printer-uri"
        ],
        "RFC 8011 requires this order"
    );
    assert_eq!(
        operation_string(&request.message, "printer-uri").as_deref(),
        Some(format!("ipp://127.0.0.1:{}/ipp/print", printer.port).as_str())
    );
    let requested = request
        .message
        .attribute(group::OPERATION, "requested-attributes")
        .unwrap();
    assert!(requested.values.contains(&kw("media-col-database")));
    assert!(requested.values.contains(&kw("document-format-supported")));
}

#[test]
fn falls_back_to_ipp_1_1() {
    let attributes = printer_attributes_with(&["application/pdf"], Vec::new());
    let printer = FakePrinter::start(move |request| {
        if request.version == (2, 0) {
            Reply::Ipp(response(request, STATUS_VERSION_NOT_SUPPORTED, Vec::new()))
        } else {
            Reply::Ipp(response(request, 0, attributes.groups.clone()))
        }
    });
    assert!(probe(&printer.target()).is_ok());
    let versions: Vec<(u8, u8)> = printer
        .received()
        .iter()
        .map(|r| r.message.version)
        .collect();
    assert_eq!(versions, [(2, 0), (1, 1)]);
}

#[test]
fn refused_requests_are_ipp_rejected() {
    let printer = FakePrinter::start(|request| {
        let mut reply = response(request, 0x040A, Vec::new());
        reply.groups[0].attributes.push(Attribute::new(
            "status-message",
            Value::Text("Unsupported format".into()),
        ));
        Reply::Ipp(reply)
    });
    let err = print_raw(&printer.target(), "job", b"^XA^XZ").unwrap_err();
    assert_eq!(err.code, ErrorCode::IppRejected);
    assert!(
        err.message
            .contains("client-error-document-format-not-supported")
    );
    assert!(err.message.contains("Unsupported format"));
    assert!(
        !err.message.contains("127.0.0.1"),
        "no address in job errors"
    );

    let err = probe(&printer.target()).unwrap_err();
    assert_eq!(err.code, ErrorCode::IppRejected);
}

#[test]
fn busy_printers_get_the_job_again() {
    // Busy twice, then accepted.
    let left = AtomicU32::new(2);
    let accept = printer_handler(printer_attributes_with(&["application/pdf"], Vec::new()));
    let printer = FakePrinter::start(move |request| {
        if request.code == OP_PRINT_JOB
            && left
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
        {
            return Reply::Ipp(response(request, 0x0507, Vec::new()));
        }
        accept(request)
    });
    assert_eq!(print_raw(&printer.target(), "job", b"^XA^XZ").unwrap(), 42);
    let documents: Vec<Vec<u8>> = printer
        .received()
        .into_iter()
        .filter(|r| r.message.code == OP_PRINT_JOB)
        .map(|r| r.document)
        .collect();
    assert_eq!(
        documents,
        vec![b"^XA^XZ".to_vec(); 3],
        "sent again, unchanged"
    );
}

#[test]
fn printers_busy_for_too_long_fail_the_job() {
    let printer = FakePrinter::start(|request| Reply::Ipp(response(request, 0x0507, Vec::new())));
    let err = print_raw(&printer.target(), "job", b"^XA^XZ").unwrap_err();
    assert_eq!(err.code, ErrorCode::IppRejected);
    assert!(err.message.contains("server-error-busy"));
    let attempts = printer.received().len();
    assert!(
        (3..=12).contains(&attempts),
        "retried with backoff, then gave up: {attempts}"
    );
}

#[test]
fn http_errors_are_ipp_rejected() {
    let printer = FakePrinter::start(|_| {
        Reply::Raw(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".to_vec())
    });
    let err = probe(&printer.target()).unwrap_err();
    assert_eq!(err.code, ErrorCode::IppRejected);
    assert!(err.message.contains("authentication"));
}

#[test]
fn garbage_responses_are_connect_failed() {
    let printer = FakePrinter::start(|_| {
        Reply::Raw(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc".to_vec())
    });
    let err = probe(&printer.target()).unwrap_err();
    assert_eq!(err.code, ErrorCode::ConnectFailed);
}

#[test]
fn unreachable_printers_are_connect_failed() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let target = IppTarget {
        host: "127.0.0.1".to_owned(),
        port,
        path: "/ipp/print".to_owned(),
        tls: false,
        pin: None,
        socket: None,
        user: None,
    };
    assert_eq!(probe(&target).unwrap_err().code, ErrorCode::ConnectFailed);
}

// ---------------------------------------------------------------------------
// TLS pinning
// ---------------------------------------------------------------------------

#[test]
fn ipps_works_with_tls_1_2_printers() {
    // Many printers only speak TLS 1.2, which verifies the handshake
    // signature through a separate path.
    let printer = FakePrinter::start_tls_with(
        printer_handler(printer_attributes_with(&["application/pdf"], Vec::new())),
        &[&rustls::version::TLS12],
    );
    let mut target = printer.target();
    target.pin = Some(tls::fingerprint(&printer.cert));
    let info = probe(&target).unwrap();
    assert_eq!(info.pin, target.pin);
}

#[test]
fn ipps_reports_and_enforces_the_certificate_pin() {
    let printer = FakePrinter::start_tls(printer_handler(printer_attributes_with(
        &["application/pdf"],
        Vec::new(),
    )));
    let expected = tls::fingerprint(&printer.cert);

    // First contact: any certificate, pin reported.
    let info = probe(&printer.target()).unwrap();
    assert_eq!(info.pin.as_deref(), Some(expected.as_str()));
    let uri = operation_string(&printer.received()[0].message, "printer-uri").unwrap();
    assert!(uri.starts_with("ipps://"));

    // Same certificate: accepted.
    let mut pinned = printer.target();
    pinned.pin = Some(expected.clone());
    assert!(probe(&pinned).is_ok());

    // Another certificate: refused before any request is sent.
    let before = printer.received().len();
    let mut other = printer.target();
    other.pin = Some(tls::fingerprint(b"another certificate"));
    let err = print_raw(&other, "job", b"secret").unwrap_err();
    assert_eq!(err.code, ErrorCode::TlsPinMismatch);
    assert_eq!(
        printer.received().len(),
        before,
        "nothing reached the server"
    );
}

// ---------------------------------------------------------------------------
// print_document
// ---------------------------------------------------------------------------

#[test]
fn sends_pdf_as_is_with_job_attributes() {
    let attributes = printer_attributes_with(
        &["application/pdf", "image/pwg-raster"],
        vec![
            Attribute::new(
                "copies-supported",
                Value::Range {
                    lower: 1,
                    upper: 99,
                },
            ),
            Attribute::new("page-ranges-supported", Value::Boolean(true)),
            Attribute::with_values("print-scaling-supported", vec![kw("none"), kw("fit")]),
        ],
    );
    let printer = FakePrinter::start(printer_handler(attributes));
    let pdf = crate::document::test_page_pdf();
    let mut settings = settings();
    settings.paper = PaperChoice::Id("iso_a4_210x297mm".to_owned());
    settings.duplex = Some(Duplex::LongEdge);
    settings.pages = Some(vec![1..=2, 5..=5]);
    settings.copies = 2;
    let (job, pages) = print_document(
        &printer.target(),
        "面单",
        &Document::Pdf(pdf.clone()),
        &settings,
    )
    .unwrap();
    assert_eq!((job, pages), (42, None));

    let received = printer.received();
    assert_eq!(received.len(), 2);
    let print = &received[1];
    assert_eq!(print.message.code, OP_PRINT_JOB);
    assert_eq!(print.document, pdf);
    assert!(print.head.to_ascii_lowercase().contains("content-length:"));
    assert_eq!(
        operation_string(&print.message, "document-format").as_deref(),
        Some("application/pdf")
    );
    assert_eq!(
        operation_string(&print.message, "job-name").as_deref(),
        Some("面单")
    );
    let m = &print.message;
    assert_eq!(job_attribute(m, "copies"), Some(&[Value::Integer(2)][..]));
    assert_eq!(
        job_attribute(m, "sides"),
        Some(&[kw("two-sided-long-edge")][..])
    );
    assert_eq!(
        job_attribute(m, "media"),
        Some(&[kw("iso_a4_210x297mm")][..])
    );
    assert_eq!(job_attribute(m, "print-scaling"), Some(&[kw("none")][..]));
    assert_eq!(
        job_attribute(m, "page-ranges"),
        Some(
            &[
                Value::Range { lower: 1, upper: 2 },
                Value::Range { lower: 5, upper: 5 }
            ][..]
        )
    );
    assert_eq!(job_attribute(m, "orientation-requested"), None);
}

/// Needs `crate::raster::render_pages`.
#[test]
fn renders_pwg_raster_when_the_printer_has_no_better_format() {
    let attributes = printer_attributes_with(
        &["image/pwg-raster"],
        vec![
            Attribute::with_values(
                "pwg-raster-document-resolution-supported",
                vec![Value::Resolution {
                    x: 72,
                    y: 72,
                    units: codec::DOTS_PER_INCH,
                }],
            ),
            Attribute::with_values("pwg-raster-document-type-supported", vec![kw("sgray_8")]),
        ],
    );
    let printer = FakePrinter::start(printer_handler(attributes));
    let (job, pages) = print_document(
        &printer.target(),
        "photo",
        &Document::Image(png(20, 10)),
        &settings(),
    )
    .unwrap();
    assert_eq!((job, pages), (42, Some(1)));

    let print = &printer.received()[1];
    assert!(
        print
            .head
            .to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
    );
    assert_eq!(
        operation_string(&print.message, "document-format").as_deref(),
        Some("image/pwg-raster")
    );
    let data = &print.document;
    assert_eq!(&data[..4], b"RaS2");
    let header = &data[4..4 + pwg::HEADER_LEN];
    let be = |offset: usize| u32::from_be_bytes(header[offset..offset + 4].try_into().unwrap());
    // A4 (the printer's media-default) at 72 dpi.
    let (width, height) = (be(372), be(376));
    assert_eq!((width, height), (595, 842));
    assert_eq!((be(276), be(280)), (72, 72));
    assert_eq!(be(400), 18, "sgray");
    assert_eq!(&header[1732..1748], b"iso_a4_210x297mm");
    let (pixels, used) = pwg::tests::decompress(
        &data[4 + pwg::HEADER_LEN..],
        width as usize,
        1,
        height as usize,
    );
    assert_eq!(used, data.len() - 4 - pwg::HEADER_LEN, "exactly one page");
    // Actual size: the 20 x 10 px image at 96 dpi is 15 x 7.5 pt; the
    // top-left corner is black, the bottom-right is white paper.
    assert_eq!(pixels[0], 0);
    assert_eq!(*pixels.last().unwrap(), 255);
}

#[test]
fn streamed_bodies_are_never_completed_after_a_producer_error() {
    let printer = FakePrinter::start(|request| Reply::Ipp(response(request, 0, Vec::new())));
    let connection = Connection::open(&printer.target(), http::REQUEST_TIMEOUT).unwrap();
    let request = print_job_request(&printer.target(), IPP_2_0, "job", PWG_RASTER, Vec::new());
    let mut produce = |writer: &mut http::BodyWriter<'_>| -> Result<(), AgentError> {
        writer.write(&[0u8; 100_000])?;
        Err(AgentError::new(ErrorCode::RenderFailed, "page 2 failed"))
    };
    let err = connection
        .post(&request.encode().unwrap(), Body::Stream(&mut produce))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::RenderFailed);
    // Give the server a moment to notice the closed connection.
    thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        printer.received().is_empty(),
        "the printer never got a complete job"
    );
}

#[test]
fn plans_follow_the_printer_formats_and_options() {
    let attributes = |formats: &[&str], extra: Vec<Attribute>| {
        PrinterAttributes::from_message(&printer_attributes_with(formats, extra))
    };
    let pdf = Document::Pdf(crate::document::test_page_pdf());
    let jpeg = Document::Image(vec![0xFF, 0xD8, 0xFF, 0xE0]);
    let png_doc = Document::Image(png(2, 2));

    // Page selection without page-ranges support: rendered.
    let mut with_pages = settings();
    with_pages.pages = Some(vec![2..=3, 5..=5]);
    let plan = plan_document(
        &attributes(&[PDF, PWG_RASTER], Vec::new()),
        &pdf,
        &with_pages,
    )
    .unwrap();
    assert_eq!(plan.format(), PWG_RASTER);
    // ... and refused when the printer cannot take raster either.
    let err = plan_document(&attributes(&[PDF], Vec::new()), &pdf, &with_pages).unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedOption);

    // Fit without print-scaling support.
    let mut fit = settings();
    fit.scale = Scale::Fit;
    assert_eq!(
        plan_document(&attributes(&[JPEG, PWG_RASTER], Vec::new()), &jpeg, &fit)
            .unwrap()
            .format(),
        PWG_RASTER
    );
    // With support it is passed through.
    let scaling = vec![Attribute::with_values(
        "print-scaling-supported",
        vec![kw("fit"), kw("none")],
    )];
    let plan = plan_document(&attributes(&[JPEG, PWG_RASTER], scaling), &jpeg, &fit).unwrap();
    assert_eq!(plan.format(), JPEG);
    assert!(matches!(
        plan.payload,
        Payload::Bytes {
            data: Data::Original,
            pages: Some(1),
            ..
        }
    ));

    // PNG: as is when supported, else converted to JPEG.
    let plan = plan_document(&attributes(&[PNG, JPEG], Vec::new()), &png_doc, &settings()).unwrap();
    assert_eq!(plan.format(), PNG);
    let plan = plan_document(&attributes(&[JPEG], Vec::new()), &png_doc, &settings()).unwrap();
    assert_eq!(plan.format(), JPEG);
    let Payload::Bytes {
        data: Data::Converted(converted),
        ..
    } = &plan.payload
    else {
        panic!("expected a converted image");
    };
    assert_eq!(image_kind(converted), Some(ImageKind::Jpeg));

    // Nothing usable.
    let err = plan_document(
        &attributes(&["application/postscript"], Vec::new()),
        &pdf,
        &settings(),
    )
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::DocumentsNotSupported);

    // Images have one page.
    let err = plan_document(&attributes(&[JPEG], Vec::new()), &jpeg, &with_pages).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidPageRange);
}

#[test]
fn unsupported_options_are_refused() {
    let printer = PrinterAttributes::from_message(&printer_attributes_with(&[PDF], Vec::new()));
    let pdf = Document::Pdf(crate::document::test_page_pdf());
    let refused =
        |settings: DocumentSettings| plan_document(&printer, &pdf, &settings).unwrap_err().code;
    let mut s = settings();
    s.duplex = Some(Duplex::ShortEdge);
    assert_eq!(refused(s), ErrorCode::UnsupportedOption);
    let mut s = settings();
    s.copies = 3; // no copies-supported
    assert_eq!(refused(s), ErrorCode::UnsupportedOption);
    let mut s = settings();
    s.tray = Some("tray-9".to_owned());
    assert_eq!(refused(s), ErrorCode::UnsupportedOption);
    let mut s = settings();
    s.color = Some(ColorMode::Color);
    assert_eq!(refused(s), ErrorCode::UnsupportedOption);
    let mut s = settings();
    s.paper = PaperChoice::Id("na_legal_8.5x14in".to_owned());
    assert_eq!(refused(s), ErrorCode::UnsupportedOption);
    let mut s = settings();
    s.orientation = Some(Orientation::Landscape);
    assert_eq!(refused(s), ErrorCode::UnsupportedOption);
}

#[test]
fn tray_and_custom_sizes_use_media_col() {
    let printer = PrinterAttributes::from_message(&printer_attributes_with(&[PDF], Vec::new()));
    let pdf = Document::Pdf(crate::document::test_page_pdf());
    let mut s = settings();
    s.paper = PaperChoice::Id("na_letter_8.5x11in".to_owned());
    s.tray = Some("tray-1".to_owned());
    let plan = plan_document(&printer, &pdf, &s).unwrap();
    let media_col = plan.job.iter().find(|a| a.name == "media-col").unwrap();
    assert_eq!(
        media_col.values,
        [Value::Collection(vec![
            Attribute::new(
                "media-size",
                Value::Collection(vec![
                    Attribute::new("x-dimension", Value::Integer(21590)),
                    Attribute::new("y-dimension", Value::Integer(27940)),
                ])
            ),
            Attribute::new("media-source", kw("tray-1")),
        ])]
    );
    assert!(plan.job.iter().all(|a| a.name != "media"));

    let mut s = settings();
    s.paper = PaperChoice::Custom {
        width_mm: 100.0,
        height_mm: 150.0,
    };
    let plan = plan_document(&printer, &pdf, &s).unwrap();
    let media_col = plan.job.iter().find(|a| a.name == "media-col").unwrap();
    assert_eq!(
        media_col.values,
        [Value::Collection(vec![Attribute::new(
            "media-size",
            Value::Collection(vec![
                Attribute::new("x-dimension", Value::Integer(10000)),
                Attribute::new("y-dimension", Value::Integer(15000)),
            ])
        )])]
    );
}

#[test]
fn raster_jobs_pick_type_resolution_and_back_side() {
    let printer = PrinterAttributes::from_message(&printer_attributes_with(
        &[PWG_RASTER],
        vec![
            Attribute::with_values(
                "print-color-mode-supported",
                vec![kw("color"), kw("monochrome")],
            ),
            Attribute::with_values(
                "pwg-raster-document-type-supported",
                vec![kw("srgb_8"), kw("sgray_8")],
            ),
            Attribute::with_values(
                "pwg-raster-document-resolution-supported",
                vec![
                    Value::Resolution {
                        x: 150,
                        y: 150,
                        units: codec::DOTS_PER_INCH,
                    },
                    Value::Resolution {
                        x: 360,
                        y: 360,
                        units: codec::DOTS_PER_INCH,
                    },
                ],
            ),
            Attribute::new("pwg-raster-document-sheet-back", kw("rotated")),
            Attribute::with_values(
                "sides-supported",
                vec![kw("one-sided"), kw("two-sided-short-edge")],
            ),
        ],
    ));
    let mut s = settings();
    s.duplex = Some(Duplex::ShortEdge);
    s.paper = PaperChoice::Id("na_letter_8.5x11in".to_owned());
    let (setup, request) = raster_job(&printer, &s).unwrap();
    assert_eq!(
        setup.raster_type,
        pwg::RasterType::Srgb8,
        "color by default"
    );
    // 600 dpi default is not a raster resolution; 360 is closest to 300.
    assert_eq!((setup.dpi_x, setup.dpi_y), (360, 360));
    assert!(setup.duplex && setup.tumble);
    assert_eq!(setup.sheet_back, pwg::SheetBack::Rotated);
    assert_eq!(setup.page_size_name, "na_letter_8.5x11in");
    assert!(request.color);
    assert_eq!(request.page.width_mm, 215.9);
    assert_eq!(request.page.height_mm, Some(279.4));

    s.color = Some(ColorMode::Monochrome);
    let (setup, request) = raster_job(&printer, &s).unwrap();
    assert_eq!(setup.raster_type, pwg::RasterType::Sgray8);
    assert!(!request.color);
}

// ---------------------------------------------------------------------------
// print_raw and job_state
// ---------------------------------------------------------------------------

#[test]
fn raw_jobs_are_octet_streams() {
    let printer = FakePrinter::start(printer_handler(printer_attributes_with(&[PDF], Vec::new())));
    let data = b"SIZE 60 mm,40 mm\r\nPRINT 1\r\n".to_vec();
    assert_eq!(print_raw(&printer.target(), "label", &data).unwrap(), 42);
    let received = printer.received();
    assert_eq!(received.len(), 1, "no extra round trip");
    assert_eq!(
        operation_string(&received[0].message, "document-format").as_deref(),
        Some("application/octet-stream")
    );
    assert_eq!(received[0].document, data);
}

#[test]
fn job_state_maps_ipp_job_states() {
    let printer = FakePrinter::start(|request| {
        let id = request
            .attribute(group::OPERATION, "job-id")
            .and_then(|a| a.values.first())
            .and_then(Value::as_int)
            .unwrap();
        let job = |state: i32, reasons: &[&str], message: Option<&str>| {
            let mut attributes = vec![
                Attribute::new("job-state", Value::Enum(state)),
                Attribute::with_values(
                    "job-state-reasons",
                    reasons.iter().map(|r| kw(r)).collect(),
                ),
            ];
            if let Some(message) = message {
                attributes.push(Attribute::new(
                    "job-printer-state-message",
                    Value::Text(message.into()),
                ));
            }
            Reply::Ipp(response(
                request,
                0,
                vec![Group {
                    tag: group::JOB,
                    attributes,
                }],
            ))
        };
        match id {
            1 => job(3, &["job-queued"], None),
            2 => job(6, &["printer-stopped", "media-empty-error"], None),
            3 => job(9, &["job-completed-successfully"], None),
            4 => job(7, &["job-canceled-at-device"], None),
            5 => job(8, &["aborted-by-system"], Some("Paper jam")),
            _ => Reply::Ipp(response(request, STATUS_NOT_FOUND, Vec::new())),
        }
    });
    let target = printer.target();
    assert_eq!(
        job_state(&target, 1).unwrap(),
        SpoolerJob::Present {
            status: vec![SpoolerJobStatus::Queued],
            printed: false,
            deleting: false
        }
    );
    assert_eq!(
        job_state(&target, 2).unwrap(),
        SpoolerJob::Present {
            status: vec![SpoolerJobStatus::Paused, SpoolerJobStatus::PaperOut],
            printed: false,
            deleting: false
        }
    );
    assert_eq!(
        job_state(&target, 3).unwrap(),
        SpoolerJob::Present {
            status: Vec::new(),
            printed: true,
            deleting: false
        }
    );
    assert!(matches!(
        job_state(&target, 4).unwrap(),
        SpoolerJob::Ended { canceled: true, .. }
    ));
    assert_eq!(
        job_state(&target, 5).unwrap(),
        SpoolerJob::Ended {
            canceled: false,
            message: "Paper jam".to_owned()
        }
    );
    assert_eq!(job_state(&target, 6).unwrap(), SpoolerJob::Gone);
    let requested = printer.received()[0]
        .message
        .attribute(group::OPERATION, "requested-attributes")
        .unwrap()
        .values
        .clone();
    assert!(requested.contains(&kw("job-state-reasons")));
}

#[test]
fn processing_jobs_without_known_reasons_are_printing() {
    assert_eq!(
        map_job_state(5, &["job-printing"], None).unwrap(),
        SpoolerJob::Present {
            status: vec![SpoolerJobStatus::Printing],
            printed: false,
            deleting: false
        }
    );
    assert_eq!(
        map_job_state(42, &[], None).unwrap_err().code,
        ErrorCode::IppRejected
    );
}

#[test]
fn job_names_are_truncated_on_character_boundaries() {
    let name = "混".repeat(100); // 300 bytes
    let truncated = truncate(&name, MAX_NAME_BYTES);
    assert_eq!(truncated.len(), 255);
    assert_eq!(truncate("abc", 255), "abc");
    assert_eq!(truncate("混沌", 4), "混");
}

#[test]
fn printer_uris_bracket_ipv6() {
    let target = IppTarget {
        host: "fe80::1".to_owned(),
        port: 631,
        path: "/ipp/print".to_owned(),
        tls: true,
        pin: None,
        socket: None,
        user: None,
    };
    assert_eq!(printer_uri(&target), "ipps://[fe80::1]:631/ipp/print");
}

// ---------------------------------------------------------------------------
// Fake CUPS scheduler on a Unix domain socket
// ---------------------------------------------------------------------------

/// A request the fake scheduler received.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub(crate) struct CupsCall {
    pub operation: u16,
    /// HTTP request target.
    pub resource: String,
    pub printer_uri: Option<String>,
    pub user: Option<String>,
    pub format: Option<String>,
    /// Job template attributes, values in `Debug` form.
    pub job: Vec<(String, String)>,
    pub document: Vec<u8>,
}

/// A CUPS scheduler with two queues: `Office_A4` ("办公室 A4", the default,
/// PDF/JPEG/PNG) and `Label_Raw` (raw queue, no `printer-info`, rejecting
/// jobs). Print-Job answers job 7; job 7 is completed.
#[cfg(unix)]
pub(crate) struct FakeCups {
    pub socket: std::path::PathBuf,
    scheduler: FakePrinter,
    _dir: tempfile::TempDir,
}

#[cfg(unix)]
impl FakeCups {
    pub(crate) fn start() -> Self {
        Self::start_with(true)
    }

    /// `queues: false`: no queue exists (CUPS then answers not-found).
    pub(crate) fn start_with(queues: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("cups.sock");
        let scheduler = FakePrinter::start_unix(&socket, move |request| fake_cups(request, queues));
        FakeCups {
            socket,
            scheduler,
            _dir: dir,
        }
    }

    pub(crate) fn calls(&self) -> Vec<CupsCall> {
        self.scheduler
            .received()
            .into_iter()
            .map(|r| CupsCall {
                operation: r.message.code,
                resource: r.head.split(' ').nth(1).unwrap_or_default().to_owned(),
                printer_uri: operation_string(&r.message, "printer-uri"),
                user: operation_string(&r.message, "requesting-user-name"),
                format: operation_string(&r.message, "document-format"),
                job: r
                    .message
                    .groups
                    .iter()
                    .filter(|g| g.tag == group::JOB)
                    .flat_map(|g| &g.attributes)
                    .map(|a| (a.name.clone(), format!("{:?}", a.values)))
                    .collect(),
                document: r.document,
            })
            .collect()
    }
}

#[cfg(unix)]
fn office_queue() -> Vec<Attribute> {
    let mut attributes = printer_attributes_with(
        &[
            "application/pdf",
            "image/jpeg",
            "image/png",
            "application/vnd.cups-raw",
        ],
        vec![
            Attribute::new("printer-name", Value::Name("Office_A4".into())),
            Attribute::new("printer-info", Value::Text("办公室 A4".into())),
            Attribute::new("printer-is-accepting-jobs", Value::Boolean(true)),
            Attribute::new("queued-job-count", Value::Integer(2)),
            Attribute::new(
                "device-uri",
                Value::Uri("ipp://alice:secret@10.0.0.5/ipp/print".into()),
            ),
            Attribute::new(
                "copies-supported",
                Value::Range {
                    lower: 1,
                    upper: 9999,
                },
            ),
            Attribute::with_values(
                "multiple-document-handling-supported",
                vec![
                    kw("separate-documents-uncollated-copies"),
                    kw("separate-documents-collated-copies"),
                ],
            ),
            Attribute::with_values(
                "orientation-requested-supported",
                vec![Value::Enum(3), Value::Enum(4)],
            ),
            Attribute::with_values(
                "print-scaling-supported",
                vec![kw("auto"), kw("fit"), kw("fill"), kw("none")],
            ),
            Attribute::new("page-ranges-supported", Value::Boolean(true)),
        ],
    );
    std::mem::take(&mut attributes.groups[0].attributes)
}

#[cfg(unix)]
fn raw_queue() -> Vec<Attribute> {
    vec![
        Attribute::new("printer-name", Value::Name("Label_Raw".into())),
        Attribute::new(
            "printer-make-and-model",
            Value::Text("Local Raw Printer".into()),
        ),
        Attribute::new("printer-state", Value::Enum(3)),
        Attribute::new("printer-state-reasons", kw("none")),
        Attribute::new("printer-is-accepting-jobs", Value::Boolean(false)),
        Attribute::new("device-uri", Value::Uri("socket://10.0.0.9:9100".into())),
        Attribute::with_values(
            "document-format-supported",
            vec![
                mime("application/octet-stream"),
                mime("application/pdf"),
                mime("application/vnd.cups-raw"),
            ],
        ),
    ]
}

#[cfg(unix)]
fn fake_cups(request: &Message, queues: bool) -> Reply {
    let printer_group = |attributes: Vec<Attribute>| Group {
        tag: group::PRINTER,
        attributes,
    };
    let not_found = || Reply::Ipp(response(request, STATUS_NOT_FOUND, Vec::new()));
    let queue = || {
        let uri = operation_string(request, "printer-uri")?;
        match uri.strip_prefix("ipp://localhost:631/printers/")? {
            "Office_A4" if queues => Some(office_queue()),
            "Label_Raw" if queues => Some(raw_queue()),
            _ => None,
        }
    };
    match request.code {
        0x4002 if queues => Reply::Ipp(response(
            request,
            0,
            vec![printer_group(office_queue()), printer_group(raw_queue())],
        )),
        0x4001 if queues => Reply::Ipp(response(
            request,
            0,
            vec![printer_group(vec![Attribute::new(
                "printer-name",
                Value::Name("Office_A4".into()),
            )])],
        )),
        OP_GET_PRINTER_ATTRIBUTES => match queue() {
            Some(attributes) => Reply::Ipp(response(request, 0, vec![printer_group(attributes)])),
            None => not_found(),
        },
        OP_PRINT_JOB => match queue() {
            Some(_) => Reply::Ipp(response(
                request,
                0,
                vec![Group {
                    tag: group::JOB,
                    attributes: vec![
                        Attribute::new("job-id", Value::Integer(7)),
                        Attribute::new("job-state", Value::Enum(3)),
                    ],
                }],
            )),
            None => not_found(),
        },
        OP_GET_JOB_ATTRIBUTES => {
            let job = request
                .attribute(group::OPERATION, "job-id")
                .and_then(|a| a.values.first())
                .and_then(Value::as_int);
            if queue().is_some() && job == Some(7) {
                Reply::Ipp(response(
                    request,
                    0,
                    vec![Group {
                        tag: group::JOB,
                        attributes: vec![
                            Attribute::new("job-state", Value::Enum(9)),
                            Attribute::new("job-state-reasons", kw("job-completed-successfully")),
                        ],
                    }],
                ))
            } else {
                not_found()
            }
        }
        _ => not_found(),
    }
}

#[cfg(unix)]
fn cups_server(fake: &FakeCups) -> IppTarget {
    IppTarget {
        host: "localhost".to_owned(),
        port: 631,
        path: "/".to_owned(),
        tls: false,
        pin: None,
        socket: Some(fake.socket.clone()),
        user: Some("alice".to_owned()),
    }
}

#[cfg(unix)]
#[test]
fn cups_lists_queues_over_a_unix_socket() {
    let fake = FakeCups::start();
    let queues = cups::printers(&cups_server(&fake)).unwrap();
    assert_eq!(queues.len(), 2);
    let office = &queues[0];
    assert_eq!(office.name, "Office_A4");
    assert_eq!(office.info.as_deref(), Some("办公室 A4"));
    assert_eq!(office.model.as_deref(), Some("HP LaserJet M404"));
    assert_eq!(office.device.as_deref(), Some("ipp://10.0.0.5/ipp/print"));
    assert_eq!(office.status.state, PrinterState::Ready);
    assert_eq!(office.status.spooler_jobs, Some(2));
    let raw = &queues[1];
    assert_eq!(raw.info, None);
    assert_eq!(
        raw.status.state,
        PrinterState::Paused,
        "a queue rejecting jobs is not ready"
    );
    assert_eq!(
        cups::default_printer(&cups_server(&fake))
            .unwrap()
            .as_deref(),
        Some("Office_A4")
    );

    let calls = fake.calls();
    assert_eq!(calls[0].operation, 0x4002);
    assert_eq!(calls[0].resource, "/");
    assert_eq!(
        calls[0].printer_uri, None,
        "scheduler operations name no printer"
    );
    assert_eq!(calls[0].user.as_deref(), Some("alice"));
    assert_eq!(calls[1].operation, 0x4001);
}

#[cfg(unix)]
#[test]
fn cups_without_queues_lists_nothing() {
    let fake = FakeCups::start_with(false);
    assert!(cups::printers(&cups_server(&fake)).unwrap().is_empty());
    assert_eq!(cups::default_printer(&cups_server(&fake)).unwrap(), None);
}

#[cfg(unix)]
#[test]
fn missing_sockets_are_connect_failed() {
    let dir = tempfile::tempdir().unwrap();
    let target = IppTarget {
        socket: Some(dir.path().join("absent.sock")),
        ..cups_server(&FakeCups::start())
    };
    assert_eq!(
        cups::printers(&target).unwrap_err().code,
        ErrorCode::ConnectFailed
    );
}

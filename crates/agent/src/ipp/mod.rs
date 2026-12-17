//! IPP/IPPS client for driverless network printers (IPP Everywhere,
//! AirPrint, Mopria) and the local CUPS scheduler. Blocking; call from a
//! blocking thread.
//!
//! Every request uses its own connection. `ipps` printers are trusted on
//! first use: [`probe`] reports the certificate fingerprint, later calls
//! refuse any other certificate (`tls_pin_mismatch`).

pub(crate) mod codec;
#[cfg(unix)]
pub(crate) mod cups;
mod http;
pub(crate) mod printer;
mod pwg;
#[cfg(test)]
pub(crate) mod tests;
pub(crate) mod tls;

use std::io::Cursor;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use self::codec::{Attribute, Group, Message, Value, group};
use self::http::{Body, BodyWriter, Connection};
use self::printer::{PrinterAttributes, Size};
use crate::error::{AgentError, ErrorCode};
use crate::model::{
    Capabilities, ColorMode, Duplex, Orientation, PrinterStatus, Scale, SpoolerJobStatus,
};
use crate::raster::{RasterRequest, TargetPage};
use crate::system::{Document, DocumentSettings, PaperChoice, SpoolerJob};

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
    /// Connect through this Unix domain socket instead of `host:port` (the
    /// local CUPS scheduler); `host` and `port` still form the URIs.
    pub socket: Option<PathBuf>,
    /// `requesting-user-name`; `None` sends `oneosx`.
    pub user: Option<String>,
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

const OP_PRINT_JOB: u16 = 0x0002;
const OP_GET_JOB_ATTRIBUTES: u16 = 0x0009;
const OP_GET_PRINTER_ATTRIBUTES: u16 = 0x000B;

const STATUS_NOT_FOUND: u16 = 0x0406;
const STATUS_GONE: u16 = 0x0407;
const STATUS_VERSION_NOT_SUPPORTED: u16 = 0x0503;

const IPP_2_0: (u8, u8) = (2, 0);
const IPP_1_1: (u8, u8) = (1, 1);

const USER_NAME: &str = "oneosx";
/// `name` values are at most 255 octets.
const MAX_NAME_BYTES: usize = 255;

const PDF: &str = "application/pdf";
const JPEG: &str = "image/jpeg";
const PNG: &str = "image/png";
const PWG_RASTER: &str = "image/pwg-raster";
const OCTET_STREAM: &str = "application/octet-stream";
/// Copies are always collated.
const COLLATED: &str = "separate-documents-collated-copies";

/// Page size when neither the job nor the printer names one.
const FALLBACK_PAGE: Size = Size { x: 21000, y: 29700 };
/// Raster resolution when the printer reports none.
const FALLBACK_DPI: u32 = 300;
/// JPEG quality for PNG images converted for printers without PNG support.
const JPEG_QUALITY: u8 = 92;

static REQUEST_ID: AtomicU32 = AtomicU32::new(1);

/// Errors: `connect_failed`, `connect_timeout`, `tls_pin_mismatch`,
/// `ipp_rejected`.
pub fn probe(target: &IppTarget) -> Result<IppPrinterInfo, AgentError> {
    let (attributes, pin, _) = printer_attributes(target)?;
    Ok(IppPrinterInfo {
        name: attributes.name.clone(),
        model: attributes.model.clone(),
        status: attributes.status(),
        capabilities: attributes.capabilities(),
        formats: attributes.formats.clone(),
        pin,
    })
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
    let (attributes, _, version) = printer_attributes(target)?;
    let plan = plan_document(&attributes, document, settings)?;
    tracing::debug!(format = plan.format(), "sending a document over IPP");
    let format = plan.format();
    let request = print_job_request(target, version, document_name, format, plan.job);
    let (response, pages) = retry_busy(|| match &plan.payload {
        Payload::Bytes { data, pages, .. } => {
            let data: &[u8] = match data {
                Data::Original => match document {
                    Document::Pdf(bytes) | Document::Image(bytes) => bytes,
                },
                Data::Converted(bytes) => bytes,
            };
            let (response, _) = exchange(target, http::PRINT_TIMEOUT, &request, Body::Bytes(data))?;
            Ok((response, *pages))
        }
        Payload::Raster {
            setup,
            request: raster,
        } => {
            let mut pages = 0;
            let mut produce = |writer: &mut BodyWriter<'_>| -> Result<(), AgentError> {
                writer.write(pwg::SYNC)?;
                let mut index = 0;
                let mut encoded = Vec::new();
                pages = crate::raster::render_pages(document, raster, &mut |page| {
                    encoded.clear();
                    pwg::encode_page(setup, index, &page, &mut encoded);
                    index += 1;
                    writer.write(&encoded)
                })?;
                Ok(())
            };
            let (response, _) = exchange(
                target,
                http::PRINT_TIMEOUT,
                &request,
                Body::Stream(&mut produce),
            )?;
            Ok((response, Some(pages)))
        }
    })?;
    check_status(&response)?;
    Ok((job_id(&response)?, pages))
}

/// Sends bytes as `application/octet-stream` (the printer auto-detects the
/// language). Returns the IPP job id.
pub fn print_raw(target: &IppTarget, document_name: &str, data: &[u8]) -> Result<u32, AgentError> {
    print_bytes(target, document_name, OCTET_STREAM, data)
}

/// `Print-Job` with `data` unchanged in `format`, falling back to IPP/1.1.
fn print_bytes(
    target: &IppTarget,
    document_name: &str,
    format: &str,
    data: &[u8],
) -> Result<u32, AgentError> {
    let mut version = IPP_2_0;
    loop {
        let request = print_job_request(target, version, document_name, format, Vec::new());
        let (response, ()) = retry_busy(|| {
            let (response, _) = exchange(target, http::PRINT_TIMEOUT, &request, Body::Bytes(data))?;
            Ok((response, ()))
        })?;
        if response.code == STATUS_VERSION_NOT_SUPPORTED && version == IPP_2_0 {
            version = IPP_1_1;
            continue;
        }
        check_status(&response)?;
        return job_id(&response);
    }
}

/// `Get-Job-Attributes`: pending/processing → `Present`, completed →
/// `Present { printed: true }`, canceled/aborted → `Ended`.
pub fn job_state(target: &IppTarget, job_id: u32) -> Result<SpoolerJob, AgentError> {
    let id = i32::try_from(job_id)
        .map_err(|_| AgentError::new(ErrorCode::BadRequest, "IPP job ids fit in 31 bits"))?;
    let (response, _, _) = request_with_fallback(target, OP_GET_JOB_ATTRIBUTES, |attributes| {
        attributes.push(Attribute::new("job-id", Value::Integer(id)));
        attributes.push(requested(&[
            "job-state",
            "job-state-reasons",
            "job-state-message",
            "job-printer-state-message",
        ]));
    })?;
    if response.code == STATUS_NOT_FOUND || response.code == STATUS_GONE {
        return Ok(SpoolerJob::Gone);
    }
    check_status(&response)?;
    let get = |name: &str| response.attribute(group::JOB, name);
    let state = get("job-state")
        .and_then(|a| a.values.first())
        .and_then(Value::as_int)
        .ok_or_else(|| {
            AgentError::new(
                ErrorCode::IppRejected,
                "the printer did not report the job state",
            )
        })?;
    let reasons: Vec<&str> = get("job-state-reasons")
        .map(|a| a.values.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let message = ["job-printer-state-message", "job-state-message"]
        .iter()
        .filter_map(|name| get(name))
        .filter_map(|a| a.values.first().and_then(Value::as_str))
        .map(str::trim)
        .find(|m| !m.is_empty())
        .map(str::to_owned);
    map_job_state(state, &reasons, message)
}

fn map_job_state(
    state: i32,
    reasons: &[&str],
    message: Option<String>,
) -> Result<SpoolerJob, AgentError> {
    match state {
        // pending, pending-held, processing, processing-stopped
        3..=6 => {
            let mut status = Vec::new();
            for reason in reasons {
                let mapped =
                    if reason.starts_with("media-empty") || reason.starts_with("media-needed") {
                        Some(SpoolerJobStatus::PaperOut)
                    } else if *reason == "printer-stopped" {
                        Some(SpoolerJobStatus::Paused)
                    } else {
                        None
                    };
                if let Some(mapped) = mapped
                    && !status.contains(&mapped)
                {
                    status.push(mapped);
                }
            }
            if status.is_empty() {
                status.push(match state {
                    3 => SpoolerJobStatus::Queued,
                    5 => SpoolerJobStatus::Printing,
                    _ => SpoolerJobStatus::Paused,
                });
            }
            Ok(SpoolerJob::Present {
                status,
                printed: false,
                deleting: false,
            })
        }
        7 => Ok(SpoolerJob::Ended {
            canceled: true,
            message: message.unwrap_or_else(|| "the job was canceled at the printer".to_owned()),
        }),
        8 => Ok(SpoolerJob::Ended {
            canceled: false,
            message: message.unwrap_or_else(|| "the printer aborted the job".to_owned()),
        }),
        9 => Ok(SpoolerJob::Present {
            status: Vec::new(),
            printed: true,
            deleting: false,
        }),
        other => Err(AgentError::new(
            ErrorCode::IppRejected,
            format!("the printer reported an unknown job state {other}"),
        )),
    }
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

fn printer_uri(target: &IppTarget) -> String {
    let scheme = if target.tls { "ipps" } else { "ipp" };
    let path = if target.path.starts_with('/') {
        ""
    } else {
        "/"
    };
    format!(
        "{scheme}://{}{path}{}",
        http::authority(&target.host, target.port),
        target.path
    )
}

fn requested(names: &[&str]) -> Attribute {
    Attribute::with_values(
        "requested-attributes",
        names
            .iter()
            .map(|n| Value::Keyword((*n).to_owned()))
            .collect(),
    )
}

/// A request with the operation attributes every operation starts with.
fn request(
    target: &IppTarget,
    version: (u8, u8),
    operation: u16,
    extra: impl FnOnce(&mut Vec<Attribute>),
) -> Message {
    let mut attributes = vec![
        Attribute::new("attributes-charset", Value::Charset("utf-8".to_owned())),
        Attribute::new(
            "attributes-natural-language",
            Value::NaturalLanguage("en".to_owned()),
        ),
        Attribute::new("printer-uri", Value::Uri(printer_uri(target))),
        Attribute::new(
            "requesting-user-name",
            Value::Name(
                truncate(target.user.as_deref().unwrap_or(USER_NAME), MAX_NAME_BYTES).to_owned(),
            ),
        ),
    ];
    extra(&mut attributes);
    Message {
        version,
        code: operation,
        request_id: REQUEST_ID.fetch_add(1, Ordering::Relaxed).max(1),
        groups: vec![Group {
            tag: group::OPERATION,
            attributes,
        }],
    }
}

fn print_job_request(
    target: &IppTarget,
    version: (u8, u8),
    document_name: &str,
    format: &str,
    job: Vec<Attribute>,
) -> Message {
    let mut message = request(target, version, OP_PRINT_JOB, |attributes| {
        attributes.push(Attribute::new(
            "job-name",
            Value::Name(truncate(document_name, MAX_NAME_BYTES).to_owned()),
        ));
        attributes.push(Attribute::new(
            "document-format",
            Value::MimeType(format.to_owned()),
        ));
    });
    if !job.is_empty() {
        message.groups.push(Group {
            tag: group::JOB,
            attributes: job,
        });
    }
    message
}

/// Longest prefix of at most `max` bytes ending on a character boundary.
fn truncate(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Sends one request on a new connection and decodes the response.
fn exchange(
    target: &IppTarget,
    timeout: Duration,
    request: &Message,
    body: Body<'_>,
) -> Result<(Message, Option<String>), AgentError> {
    let encoded = request.encode().map_err(|err| {
        AgentError::new(
            ErrorCode::Internal,
            format!("cannot encode the IPP request: {err}"),
        )
    })?;
    let connection = Connection::open(target, timeout)?;
    let pin = connection.pin().map(str::to_owned);
    let response = connection.post(&encoded, body)?;
    let (message, _) = Message::decode(&response).map_err(|err| {
        AgentError::new(
            ErrorCode::ConnectFailed,
            format!("the printer sent an invalid IPP response: {err}"),
        )
    })?;
    Ok((message, pin))
}

/// A response, the certificate pin (ipps) and the IPP version that worked.
type Answer<T> = (T, Option<String>, (u8, u8));

/// Sends a request without document data as IPP/2.0, retrying as IPP/1.1
/// when the printer refuses the version. Returns the response (any status),
/// the certificate pin and the version that worked.
fn request_with_fallback(
    target: &IppTarget,
    operation: u16,
    extra: impl Fn(&mut Vec<Attribute>),
) -> Result<Answer<Message>, AgentError> {
    let mut version = IPP_2_0;
    loop {
        let message = request(target, version, operation, &extra);
        let (response, pin) = exchange(target, http::REQUEST_TIMEOUT, &message, Body::Bytes(&[]))?;
        if response.code == STATUS_VERSION_NOT_SUPPORTED && version == IPP_2_0 {
            version = IPP_1_1;
            continue;
        }
        return Ok((response, pin, version));
    }
}

fn printer_attributes(target: &IppTarget) -> Result<Answer<PrinterAttributes>, AgentError> {
    let (response, pin, version) =
        request_with_fallback(target, OP_GET_PRINTER_ATTRIBUTES, |attributes| {
            attributes.push(requested(printer::REQUESTED));
        })?;
    check_status(&response)?;
    Ok((PrinterAttributes::from_message(&response), pin, version))
}

/// Answers of a printer that prints one job at a time (or is briefly
/// unable to take one): service-unavailable, temporary-error, busy. The job
/// was not accepted, so sending it again cannot print it twice.
const BUSY_STATUSES: [u16; 3] = [0x0502, 0x0505, 0x0507];
#[cfg(not(test))]
const BUSY_FIRST_DELAY: Duration = Duration::from_secs(1);
#[cfg(test)]
const BUSY_FIRST_DELAY: Duration = Duration::from_millis(10);
#[cfg(not(test))]
const BUSY_MAX_DELAY: Duration = Duration::from_secs(10);
#[cfg(test)]
const BUSY_MAX_DELAY: Duration = Duration::from_millis(40);
/// How long a busy printer is retried before the job fails with its answer.
#[cfg(not(test))]
const BUSY_RETRY_LIMIT: Duration = Duration::from_secs(120);
#[cfg(test)]
const BUSY_RETRY_LIMIT: Duration = Duration::from_millis(300);

/// Runs a `Print-Job` exchange until the printer stops answering busy
/// ([`BUSY_STATUSES`]), with backoff, for up to [`BUSY_RETRY_LIMIT`]; then
/// returns the last answer. Blocking.
fn retry_busy<T>(
    mut send: impl FnMut() -> Result<(Message, T), AgentError>,
) -> Result<(Message, T), AgentError> {
    let started = Instant::now();
    let mut delay = BUSY_FIRST_DELAY;
    loop {
        let (response, extra) = send()?;
        if !BUSY_STATUSES.contains(&response.code) || started.elapsed() + delay > BUSY_RETRY_LIMIT {
            return Ok((response, extra));
        }
        tracing::info!(
            status = %status_name(response.code),
            delay_ms = delay.as_millis(),
            "the printer is busy; sending the job again"
        );
        std::thread::sleep(delay);
        delay = (delay * 2).min(BUSY_MAX_DELAY);
    }
}

/// Successful status codes are 0x0000..=0x00FF.
fn check_status(response: &Message) -> Result<(), AgentError> {
    if response.code <= 0x00FF {
        return Ok(());
    }
    let detail = ["status-message", "detailed-status-message"]
        .iter()
        .filter_map(|name| response.attribute(group::OPERATION, name))
        .filter_map(|a| a.values.first().and_then(Value::as_str))
        .map(str::trim)
        .find(|m| !m.is_empty());
    let status = status_name(response.code);
    let message = match detail {
        Some(detail) => format!("the printer refused the request: {status} ({detail})"),
        None => format!("the printer refused the request: {status}"),
    };
    Err(AgentError::new(ErrorCode::IppRejected, message))
}

fn status_name(code: u16) -> String {
    let name = match code {
        0x0400 => "client-error-bad-request",
        0x0401 => "client-error-forbidden",
        0x0402 => "client-error-not-authenticated",
        0x0403 => "client-error-not-authorized",
        0x0404 => "client-error-not-possible",
        0x0405 => "client-error-timeout",
        0x0406 => "client-error-not-found",
        0x0407 => "client-error-gone",
        0x0408 => "client-error-request-entity-too-large",
        0x0409 => "client-error-request-value-too-long",
        0x040A => "client-error-document-format-not-supported",
        0x040B => "client-error-attributes-or-values-not-supported",
        0x040C => "client-error-uri-scheme-not-supported",
        0x040D => "client-error-charset-not-supported",
        0x040E => "client-error-conflicting-attributes",
        0x040F => "client-error-compression-not-supported",
        0x0410 => "client-error-compression-error",
        0x0411 => "client-error-document-format-error",
        0x0412 => "client-error-document-access-error",
        0x0500 => "server-error-internal-error",
        0x0501 => "server-error-operation-not-supported",
        0x0502 => "server-error-service-unavailable",
        0x0503 => "server-error-version-not-supported",
        0x0504 => "server-error-device-error",
        0x0505 => "server-error-temporary-error",
        0x0506 => "server-error-not-accepting-jobs",
        0x0507 => "server-error-busy",
        0x0508 => "server-error-job-canceled",
        0x0509 => "server-error-multiple-document-jobs-not-supported",
        _ => return format!("status 0x{code:04x}"),
    };
    name.to_owned()
}

fn job_id(response: &Message) -> Result<u32, AgentError> {
    response
        .attribute(group::JOB, "job-id")
        .and_then(|a| a.values.first())
        .and_then(Value::as_int)
        .and_then(|id| u32::try_from(id).ok())
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            AgentError::new(
                ErrorCode::IppRejected,
                "the printer accepted the job but returned no job id",
            )
        })
}

// ---------------------------------------------------------------------------
// Document planning: format, job attributes, rendering
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum Data {
    /// The document bytes unchanged.
    Original,
    /// The document converted (PNG to JPEG).
    Converted(Vec<u8>),
}

#[derive(Debug)]
enum Payload {
    Bytes {
        format: &'static str,
        data: Data,
        pages: Option<u32>,
    },
    Raster {
        setup: pwg::JobSetup,
        request: RasterRequest,
    },
}

#[derive(Debug)]
struct Plan {
    payload: Payload,
    /// Job template attributes.
    job: Vec<Attribute>,
}

impl Plan {
    fn format(&self) -> &'static str {
        match &self.payload {
            Payload::Bytes { format, .. } => format,
            Payload::Raster { .. } => PWG_RASTER,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageKind {
    Jpeg,
    Png,
}

fn image_kind(data: &[u8]) -> Option<ImageKind> {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageKind::Jpeg)
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageKind::Png)
    } else {
        None
    }
}

fn unsupported(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::UnsupportedOption, message)
}

/// Chooses how to send `document` and which job attributes to set.
fn plan_document(
    printer: &PrinterAttributes,
    document: &Document,
    settings: &DocumentSettings,
) -> Result<Plan, AgentError> {
    let mut job = common_job_attributes(printer, settings)?;
    let raster = printer.supports_format(PWG_RASTER);
    let direct = match document {
        Document::Pdf(_) => printer.supports_format(PDF).then_some((PDF, None)),
        Document::Image(data) => {
            if let Some(pages) = &settings.pages
                && !pages.iter().any(|range| range.contains(&1))
            {
                return Err(AgentError::new(
                    ErrorCode::InvalidPageRange,
                    "an image has a single page; pages must include 1",
                ));
            }
            match image_kind(data) {
                Some(ImageKind::Jpeg) if printer.supports_format(JPEG) => Some((JPEG, Some(1))),
                Some(ImageKind::Png) if printer.supports_format(PNG) => Some((PNG, Some(1))),
                Some(ImageKind::Png) if printer.supports_format(JPEG) => Some((JPEG, Some(1))),
                Some(_) => None,
                None => {
                    return Err(AgentError::new(
                        ErrorCode::InvalidDocument,
                        "the image is neither PNG nor JPEG",
                    ));
                }
            }
        }
    };
    if let Some((format, pages)) = direct {
        match direct_job_attributes(printer, document, settings) {
            Ok(extra) => {
                job.extend(extra);
                let data = match document {
                    Document::Image(bytes)
                        if image_kind(bytes) == Some(ImageKind::Png) && format == JPEG =>
                    {
                        Data::Converted(png_to_jpeg(bytes)?)
                    }
                    _ => Data::Original,
                };
                return Ok(Plan {
                    payload: Payload::Bytes {
                        format,
                        data,
                        pages,
                    },
                    job,
                });
            }
            Err(reason) if !raster => return Err(unsupported(reason)),
            Err(reason) => {
                tracing::debug!(%reason, "rendering the document because the printer cannot apply the options");
            }
        }
    }
    if !raster {
        return Err(AgentError::new(
            ErrorCode::DocumentsNotSupported,
            "the printer accepts none of the document formats the agent can send (PDF, JPEG, PNG, PWG raster)",
        ));
    }
    let (setup, request) = raster_job(printer, settings)?;
    Ok(Plan {
        payload: Payload::Raster { setup, request },
        job,
    })
}

/// Attributes for every format: copies, sides, color mode, media.
fn common_job_attributes(
    printer: &PrinterAttributes,
    settings: &DocumentSettings,
) -> Result<Vec<Attribute>, AgentError> {
    let mut job = Vec::new();
    if settings.copies > 1 {
        let copies = i32::from(settings.copies);
        match printer.copies {
            Some((lower, upper)) if (lower..=upper).contains(&copies) => {}
            Some((_, upper)) => {
                return Err(unsupported(format!(
                    "this printer prints at most {upper} copies"
                )));
            }
            None => return Err(unsupported("this printer does not support copies")),
        }
        job.push(Attribute::new("copies", Value::Integer(copies)));
        if printer.document_handling.iter().any(|h| h == COLLATED) {
            job.push(Attribute::new(
                "multiple-document-handling",
                Value::Keyword(COLLATED.to_owned()),
            ));
        }
    }
    if let Some(duplex) = settings.duplex {
        let sides = match duplex {
            Duplex::Simplex => "one-sided",
            Duplex::LongEdge => "two-sided-long-edge",
            Duplex::ShortEdge => "two-sided-short-edge",
        };
        if printer.sides.iter().any(|s| s == sides) {
            job.push(Attribute::new("sides", Value::Keyword(sides.to_owned())));
        } else if duplex != Duplex::Simplex {
            return Err(unsupported(format!(
                "this printer does not support {sides}"
            )));
        }
    }
    match settings.color {
        Some(ColorMode::Color) => {
            if printer.color_modes.iter().any(|m| m == "color") {
                job.push(Attribute::new(
                    "print-color-mode",
                    Value::Keyword("color".to_owned()),
                ));
            } else if !printer.supports_color() {
                return Err(unsupported(
                    "color printing is not supported by this printer",
                ));
            }
        }
        Some(ColorMode::Monochrome) if printer.color_modes.iter().any(|m| m == "monochrome") => {
            job.push(Attribute::new(
                "print-color-mode",
                Value::Keyword("monochrome".to_owned()),
            ));
        }
        Some(ColorMode::Monochrome) | None => {}
    }
    if let Some(tray) = &settings.tray
        && !printer.sources.iter().any(|s| s == tray)
    {
        return Err(unsupported(format!(
            "tray {tray:?} is not supported by this printer"
        )));
    }
    let size = match &settings.paper {
        PaperChoice::DriverDefault => None,
        PaperChoice::Id(id) => {
            if !printer.media.iter().any(|m| m == id) {
                return Err(unsupported(format!(
                    "paper {id:?} is not supported by this printer"
                )));
            }
            if settings.tray.is_none() {
                job.push(Attribute::new("media", Value::Keyword(id.clone())));
                None
            } else {
                Some(printer.media_size(id).ok_or_else(|| {
                    unsupported(format!("paper {id:?} cannot be combined with a tray"))
                })?)
            }
        }
        PaperChoice::Custom {
            width_mm,
            height_mm,
        } => {
            if !printer.custom_sizes {
                return Err(unsupported(
                    "custom paper sizes are not supported by this printer",
                ));
            }
            Some(Size::from_mm(*width_mm, *height_mm))
        }
    };
    if size.is_some() || settings.tray.is_some() {
        let mut members = Vec::new();
        if let Some(size) = size {
            members.push(Attribute::new(
                "media-size",
                Value::Collection(vec![
                    Attribute::new("x-dimension", Value::Integer(size.x)),
                    Attribute::new("y-dimension", Value::Integer(size.y)),
                ]),
            ));
        }
        if let Some(tray) = &settings.tray {
            members.push(Attribute::new("media-source", Value::Keyword(tray.clone())));
        }
        job.push(Attribute::new("media-col", Value::Collection(members)));
    }
    Ok(job)
}

/// Attributes the printer must apply itself when it gets the document as
/// is. `Err` explains which option it cannot apply (the agent then renders
/// the document instead, when it can).
fn direct_job_attributes(
    printer: &PrinterAttributes,
    document: &Document,
    settings: &DocumentSettings,
) -> Result<Vec<Attribute>, String> {
    let mut job = Vec::new();
    if settings.color == Some(ColorMode::Monochrome)
        && printer.supports_color()
        && !printer.color_modes.iter().any(|m| m == "monochrome")
    {
        return Err("the printer cannot be asked to print in monochrome".to_owned());
    }
    if let Some(orientation) = settings.orientation {
        let value = match orientation {
            Orientation::Portrait => 3,
            Orientation::Landscape => 4,
        };
        if !printer.orientations.contains(&value) {
            return Err(format!(
                "the printer cannot apply orientation {}",
                if value == 3 { "portrait" } else { "landscape" }
            ));
        }
        job.push(Attribute::new("orientation-requested", Value::Enum(value)));
    }
    let scaling = match settings.scale {
        Scale::Actual => "none",
        Scale::Fit => "fit",
        Scale::Fill => "fill",
    };
    if printer.scalings.iter().any(|s| s == scaling) {
        job.push(Attribute::new(
            "print-scaling",
            Value::Keyword(scaling.to_owned()),
        ));
    } else if !(printer.scalings.is_empty() && settings.scale == Scale::Actual) {
        return Err(format!("the printer cannot apply print-scaling {scaling}"));
    }
    if let (Document::Pdf(_), Some(pages)) = (document, &settings.pages) {
        if !printer.page_ranges {
            return Err("the printer cannot select pages".to_owned());
        }
        job.push(Attribute::with_values(
            "page-ranges",
            pages.iter().map(page_range_value).collect(),
        ));
    }
    Ok(job)
}

fn page_range_value(range: &RangeInclusive<u32>) -> Value {
    let clamp = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
    Value::Range {
        lower: clamp(*range.start()),
        upper: clamp(*range.end()),
    }
}

/// PWG raster type, resolution and page for rendering.
fn raster_job(
    printer: &PrinterAttributes,
    settings: &DocumentSettings,
) -> Result<(pwg::JobSetup, RasterRequest), AgentError> {
    use pwg::RasterType;
    let want_color = match settings.color {
        Some(ColorMode::Color) => true,
        Some(ColorMode::Monochrome) => false,
        None => {
            printer.supports_color()
                && !matches!(
                    printer.color_mode_default.as_deref(),
                    Some("monochrome" | "process-monochrome" | "auto-monochrome")
                )
        }
    };
    let has = |kind: RasterType| {
        if printer.raster_types.is_empty() {
            // IPP Everywhere requires both.
            matches!(kind, RasterType::Sgray8 | RasterType::Srgb8)
        } else {
            printer.raster_types.iter().any(|t| t == kind.keyword())
        }
    };
    let raster_type = if want_color && has(RasterType::Srgb8) {
        RasterType::Srgb8
    } else if settings.color == Some(ColorMode::Color) {
        return Err(unsupported(
            "the printer does not accept color raster pages",
        ));
    } else if has(RasterType::Sgray8) {
        RasterType::Sgray8
    } else if has(RasterType::Srgb8) {
        RasterType::Srgb8
    } else if has(RasterType::Black1) {
        RasterType::Black1
    } else {
        return Err(AgentError::new(
            ErrorCode::DocumentsNotSupported,
            "the printer accepts no PWG raster type the agent can produce",
        ));
    };

    let (dpi_x, dpi_y) = raster_resolution(printer);
    let (size, page_size_name) = match &settings.paper {
        PaperChoice::Id(id) => (
            printer
                .media_size(id)
                .ok_or_else(|| unsupported(format!("the size of paper {id:?} is unknown")))?,
            id.clone(),
        ),
        PaperChoice::Custom {
            width_mm,
            height_mm,
        } => (Size::from_mm(*width_mm, *height_mm), String::new()),
        PaperChoice::DriverDefault => printer
            .media_default
            .as_ref()
            .and_then(|id| printer.media_size(id).map(|size| (size, id.clone())))
            .unwrap_or((FALLBACK_PAGE, String::new())),
    };
    let page_size_name = if printer::parse_media_name(&page_size_name).is_some() {
        page_size_name
    } else {
        String::new()
    };
    let to_u16 = |dpi: u32| {
        u16::try_from(dpi).map_err(|_| unsupported("the printer resolution is out of range"))
    };
    let request = RasterRequest {
        dpi_x: to_u16(dpi_x)?,
        dpi_y: to_u16(dpi_y)?,
        page: TargetPage {
            width_mm: size.width_mm(),
            height_mm: Some(size.height_mm()),
        },
        orientation: settings.orientation,
        scale: settings.scale,
        pages: settings.pages.clone(),
        color: raster_type == RasterType::Srgb8 && want_color,
    };
    let duplex = matches!(settings.duplex, Some(Duplex::LongEdge | Duplex::ShortEdge));
    let setup = pwg::JobSetup {
        raster_type,
        dpi_x,
        dpi_y,
        duplex,
        tumble: settings.duplex == Some(Duplex::ShortEdge),
        sheet_back: pwg::SheetBack::from_keyword(printer.sheet_back.as_deref()),
        page_size_name,
    };
    Ok((setup, request))
}

/// The printer's default resolution when it accepts it for raster pages,
/// else the supported raster resolution closest to 300 dpi.
fn raster_resolution(printer: &PrinterAttributes) -> (u32, u32) {
    let candidates = &printer.raster_resolutions;
    match printer.resolution_default {
        Some(default) if candidates.is_empty() || candidates.contains(&default) => default,
        _ => candidates
            .iter()
            .copied()
            .min_by_key(|(x, y)| x.abs_diff(FALLBACK_DPI) + y.abs_diff(FALLBACK_DPI))
            .unwrap_or((FALLBACK_DPI, FALLBACK_DPI)),
    }
}

/// Re-encodes a PNG as JPEG for printers without PNG support: transparency
/// becomes white, EXIF orientation is applied.
fn png_to_jpeg(png: &[u8]) -> Result<Vec<u8>, AgentError> {
    use image::ImageDecoder as _;
    let invalid = |err: image::ImageError| {
        AgentError::new(
            ErrorCode::InvalidDocument,
            format!("cannot read the image: {err}"),
        )
    };
    let mut decoder = image::codecs::png::PngDecoder::new(Cursor::new(png)).map_err(invalid)?;
    let orientation = decoder.orientation().map_err(invalid)?;
    let mut image = image::DynamicImage::from_decoder(decoder).map_err(invalid)?;
    image.apply_orientation(orientation);
    let rgba = image.to_rgba8();
    let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
    for (target, source) in rgb.pixels_mut().zip(rgba.pixels()) {
        let alpha = u32::from(source[3]);
        for channel in 0..3 {
            let blended = (u32::from(source[channel]) * alpha + 255 * (255 - alpha) + 127) / 255;
            target[channel] = blended as u8;
        }
    }
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
        .encode_image(&rgb)
        .map_err(|err| {
            AgentError::new(
                ErrorCode::RenderFailed,
                format!("cannot convert the image to JPEG: {err}"),
            )
        })?;
    Ok(out)
}

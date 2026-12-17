//! Print jobs: requests, records, states and content encoding.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

use crate::encode;
use crate::error::{AgentError, ErrorCode};
use crate::model::{LabelTemplate, PrintOptions, PrinterProfile, SpoolerJobStatus};

pub(crate) const MAX_COPIES: u16 = 100;
pub(crate) const DEFAULT_DOCUMENT_NAME: &str = "oneosx print job";
const MAX_DOCUMENT_NAME_CHARS: usize = 128;
const MAX_IDEMPOTENCY_KEY_CHARS: usize = 128;
/// Upper bound for the bytes of one document after encoding and copies, so a
/// small request cannot make the agent allocate gigabytes.
pub(crate) const MAX_DOCUMENT_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Sending,
    /// The transport accepted every byte. Not the same as printed.
    Submitted,
    /// Paper came out (reported by printers that can tell; M2).
    Printed,
    Failed,
    Canceled,
    Expired,
}

impl JobState {
    /// A state the job cannot leave. `submitted` can still become `printed`
    /// (or `failed`) while the spooler job is tracked.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Printed | Self::Failed | Self::Canceled | Self::Expired
        )
    }
}

/// Who submitted a job. Jobs are only visible to the source that created
/// them (and to the desktop UI).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Source {
    /// A browser page on this computer.
    Origin { origin: String },
    /// A paired phone or app using a bearer token.
    Device {
        device_id: String,
        device_name: String,
    },
    /// The desktop UI over IPC.
    Local,
    /// An AirPrint / Mopria client printing to a printer the user shared on
    /// the LAN; `client` is its IP address.
    Shared { client: String },
    /// Bytes received on a virtual RAW port (`port`) from `client`, an IP
    /// address.
    RawPort { port: u16, client: String },
}

impl Source {
    /// Whether both values denote the same principal. Device names are a
    /// display snapshot and do not take part.
    pub fn same_principal(&self, other: &Source) -> bool {
        match (self, other) {
            (Self::Origin { origin: a }, Self::Origin { origin: b }) => a == b,
            (Self::Device { device_id: a, .. }, Self::Device { device_id: b, .. }) => a == b,
            (Self::Local, Self::Local) => true,
            (Self::Shared { client: a }, Self::Shared { client: b }) => a == b,
            (
                Self::RawPort { port: a, client: c },
                Self::RawPort { port: b, client: d },
            ) => a == b && c == d,
            _ => false,
        }
    }

    /// Scope of idempotency keys.
    pub(crate) fn principal_key(&self) -> String {
        match self {
            Self::Origin { origin } => format!("origin:{origin}"),
            Self::Device { device_id, .. } => format!("device:{device_id}"),
            Self::Local => "local".to_owned(),
            Self::Shared { client } => format!("shared:{client}"),
            Self::RawPort { port, client } => format!("raw:{port}:{client}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentType {
    Raw,
    Text,
    Label,
    Pdf,
    Image,
    Html,
    Template,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum JobContent {
    /// Standard base64; the decoded bytes are sent unchanged.
    Raw { data: String },
    /// Text encoded with `encoding` (default: the printer profile's).
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        encoding: Option<String>,
    },
    /// Rendered into the printer's command language.
    Label { label: LabelTemplate },
    /// Standard base64 PDF file.
    Pdf { data: String },
    /// Standard base64 PNG or JPEG image.
    Image { data: String },
    /// Self-contained HTML, rendered to PDF by the configured renderer.
    Html {
        #[serde(alias = "data")]
        html: String,
    },
    /// A print template filled with `data`: one page per record of an
    /// array, one page for an object or no data. Printed like HTML.
    Template {
        template: Box<crate::template::PrintTemplate>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
    },
}

impl JobContent {
    pub fn content_type(&self) -> ContentType {
        match self {
            Self::Raw { .. } => ContentType::Raw,
            Self::Text { .. } => ContentType::Text,
            Self::Label { .. } => ContentType::Label,
            Self::Pdf { .. } => ContentType::Pdf,
            Self::Image { .. } => ContentType::Image,
            Self::Html { .. } => ContentType::Html,
            Self::Template { .. } => ContentType::Template,
        }
    }

    pub fn is_document(&self) -> bool {
        matches!(
            self,
            Self::Pdf { .. } | Self::Image { .. } | Self::Html { .. } | Self::Template { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobRequest {
    /// Printer id; the default printer when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub printer: Option<String>,
    pub content: JobContent,
    /// 1..=100, default 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copies: Option<u16>,
    /// 1..=128 chars, scoped to the submitting source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_name: Option<String>,
    /// Print settings for document content, refused on raw, text and label
    /// jobs.
    #[serde(
        default,
        alias = "printOptions",
        skip_serializing_if = "Option::is_none"
    )]
    pub options: Option<PrintOptions>,
}

/// A job as reported to clients. Never holds the content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecord {
    pub id: String,
    pub printer: String,
    pub printer_name: String,
    pub content_type: ContentType,
    pub document_name: String,
    pub copies: u16,
    pub state: JobState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<AgentError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_job_id: Option<u32>,
    /// Pages sent per copy, for document jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
    /// Whether the spooler job is being polled for its real outcome.
    #[serde(default)]
    pub tracking: bool,
    /// Live spooler status, while `submitted` and still tracked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spooler: Option<Vec<SpoolerJobStatus>>,
    /// A page-1 thumbnail is kept ([`Agent::job_thumbnail`]).
    ///
    /// [`Agent::job_thumbnail`]: crate::Agent::job_thumbnail
    #[serde(default, skip_serializing_if = "is_false")]
    pub thumbnail: bool,
    /// What was sent to the printer is kept ([`Agent::job_output`]).
    ///
    /// [`Agent::job_output`]: crate::Agent::job_output
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<OutputInfo>,
    pub source: Source,
    pub created_at: String,
    pub updated_at: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// What was kept of a job's output: the kind of bytes and their length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputInfo {
    pub kind: OutputKind,
    pub size: u64,
}

/// The bytes a job sent to its printer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    /// Raw bytes, encoded text or label commands, or the command-language
    /// bytes a document was rasterized into.
    Commands,
    Pdf,
    /// A PNG or JPEG image, as sent.
    Image,
}

impl OutputKind {
    /// File extension of the output: `pdf`, `png`, `jpg` or `prn`.
    /// `bytes` decides PNG or JPEG for images.
    pub fn extension(self, bytes: &[u8]) -> &'static str {
        match self {
            Self::Commands => "prn",
            Self::Pdf => "pdf",
            Self::Image if is_png(bytes) => "png",
            Self::Image => "jpg",
        }
    }

    /// MIME type of the output. `bytes` decides PNG or JPEG for images.
    pub fn mime(self, bytes: &[u8]) -> &'static str {
        match self {
            Self::Commands => "application/octet-stream",
            Self::Pdf => "application/pdf",
            Self::Image if is_png(bytes) => "image/png",
            Self::Image => "image/jpeg",
        }
    }
}

fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

impl JobRecord {
    /// The job will not change again: a terminal state, or `submitted` for
    /// a transport that cannot report the real outcome.
    pub fn is_settled(&self) -> bool {
        if self.state == JobState::Submitted {
            !self.tracking
        } else {
            self.state.is_terminal()
        }
    }
}

/// A request whose scalar fields passed validation.
#[derive(Debug)]
pub(crate) struct ValidRequest {
    pub printer: Option<String>,
    pub content: JobContent,
    pub copies: u16,
    pub idempotency_key: Option<String>,
    pub document_name: String,
    pub options: Option<PrintOptions>,
}

pub(crate) fn validate(request: JobRequest) -> Result<ValidRequest, AgentError> {
    let copies = request.copies.unwrap_or(1);
    if !(1..=MAX_COPIES).contains(&copies) {
        return Err(bad_request(format!(
            "copies must be 1..={MAX_COPIES}, got {copies}"
        )));
    }
    if let Some(key) = &request.idempotency_key {
        let chars = key.chars().count();
        if !(1..=MAX_IDEMPOTENCY_KEY_CHARS).contains(&chars) {
            return Err(bad_request(format!(
                "idempotencyKey must be 1..={MAX_IDEMPOTENCY_KEY_CHARS} characters"
            )));
        }
    }
    let document_name = match request.document_name.as_deref().map(str::trim) {
        None | Some("") => DEFAULT_DOCUMENT_NAME.to_owned(),
        Some(name) => {
            if name.chars().count() > MAX_DOCUMENT_NAME_CHARS {
                return Err(bad_request(format!(
                    "documentName must be at most {MAX_DOCUMENT_NAME_CHARS} characters"
                )));
            }
            if name.chars().any(char::is_control) {
                return Err(bad_request(
                    "documentName must not contain control characters",
                ));
            }
            name.to_owned()
        }
    };
    if request.printer.as_deref() == Some("") {
        return Err(bad_request("printer must not be empty"));
    }
    if request.options.is_some() && !request.content.is_document() {
        return Err(bad_request(
            "options are only supported for pdf, image, html and template jobs",
        ));
    }
    Ok(ValidRequest {
        printer: request.printer,
        content: request.content,
        copies,
        idempotency_key: request.idempotency_key,
        document_name,
        options: request.options,
    })
}

/// Produces the document bytes for `content`. Raw and text payloads are
/// repeated `copies` times in one document; labels pass `copies` to the
/// encoder (`PRINT 1,n`).
pub(crate) fn encode_content(
    content: &JobContent,
    copies: u16,
    profile: &PrinterProfile,
) -> Result<Vec<u8>, AgentError> {
    match content {
        JobContent::Raw { data } => {
            let bytes = STANDARD.decode(data).map_err(|err| {
                AgentError::new(ErrorCode::InvalidBase64, format!("content.data: {err}"))
            })?;
            repeat(bytes, copies)
        }
        JobContent::Text { text, encoding } => {
            if text.is_empty() {
                return Err(empty_content());
            }
            let label = encoding.as_deref().unwrap_or(&profile.encoding);
            repeat(encode::encode_text(text, label)?, copies)
        }
        JobContent::Label { label } => {
            let bytes = encode::encode_label(label, copies, profile)?;
            check_size(bytes.len())?;
            Ok(bytes)
        }
        JobContent::Pdf { .. }
        | JobContent::Image { .. }
        | JobContent::Html { .. }
        | JobContent::Template { .. } => Err(AgentError::new(
            ErrorCode::Internal,
            "document content has no byte encoding",
        )),
    }
}

fn repeat(bytes: Vec<u8>, copies: u16) -> Result<Vec<u8>, AgentError> {
    if bytes.is_empty() {
        return Err(empty_content());
    }
    check_size(bytes.len().saturating_mul(usize::from(copies)))?;
    Ok(if copies == 1 {
        bytes
    } else {
        bytes.repeat(usize::from(copies))
    })
}

pub(crate) fn check_size(len: usize) -> Result<(), AgentError> {
    if len > MAX_DOCUMENT_BYTES {
        return Err(AgentError::new(
            ErrorCode::PayloadTooLarge,
            format!("the document would be {len} bytes; at most {MAX_DOCUMENT_BYTES} are allowed"),
        ));
    }
    Ok(())
}

pub(crate) fn empty_content() -> AgentError {
    AgentError::new(ErrorCode::EmptyContent, "the job content is empty")
}

fn bad_request(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::BadRequest, message)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn raw(data: &str) -> JobContent {
        JobContent::Raw {
            data: data.to_owned(),
        }
    }

    fn request(content: JobContent) -> JobRequest {
        JobRequest {
            printer: None,
            content,
            copies: None,
            idempotency_key: None,
            document_name: None,
            options: None,
        }
    }

    #[test]
    fn raw_bytes_pass_unchanged_and_repeat_per_copy() {
        let profile = PrinterProfile::default();
        // "SIZE\r\n\x00\xff" — CRLF and non-UTF-8 bytes must survive.
        let bytes = encode_content(&raw("U0laRQ0KAP8="), 1, &profile).unwrap();
        assert_eq!(bytes, b"SIZE\r\n\x00\xff");
        let bytes = encode_content(&raw("QUI="), 3, &profile).unwrap();
        assert_eq!(bytes, b"ABABAB");
    }

    #[test]
    fn raw_content_errors() {
        let profile = PrinterProfile::default();
        let err = encode_content(&raw("not base64!"), 1, &profile).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidBase64);
        let err = encode_content(&raw(""), 1, &profile).unwrap_err();
        assert_eq!(err.code, ErrorCode::EmptyContent);
        let text = JobContent::Text {
            text: String::new(),
            encoding: None,
        };
        assert_eq!(
            encode_content(&text, 1, &profile).unwrap_err().code,
            ErrorCode::EmptyContent
        );
    }

    #[test]
    fn oversized_documents_are_refused_before_allocation() {
        let profile = PrinterProfile::default();
        // 1 MiB of zeros times 100 copies exceeds the cap.
        let data = STANDARD.encode(vec![0u8; 1024 * 1024]);
        let err = encode_content(&raw(&data), 100, &profile).unwrap_err();
        assert_eq!(err.code, ErrorCode::PayloadTooLarge);
    }

    #[test]
    fn validation_applies_defaults_and_limits() {
        let valid = validate(request(raw("QQ=="))).unwrap();
        assert_eq!(valid.copies, 1);
        assert_eq!(valid.document_name, DEFAULT_DOCUMENT_NAME);

        for copies in [0, 101] {
            let mut req = request(raw("QQ=="));
            req.copies = Some(copies);
            assert_eq!(validate(req).unwrap_err().code, ErrorCode::BadRequest);
        }
        for key in [String::new(), "k".repeat(129)] {
            let mut req = request(raw("QQ=="));
            req.idempotency_key = Some(key);
            assert_eq!(validate(req).unwrap_err().code, ErrorCode::BadRequest);
        }
        let mut req = request(raw("QQ=="));
        req.idempotency_key = Some("键".repeat(128));
        assert!(validate(req).is_ok());

        let mut req = request(raw("QQ=="));
        req.document_name = Some("  Waybill SF123  ".to_owned());
        assert_eq!(validate(req).unwrap().document_name, "Waybill SF123");
        let mut req = request(raw("QQ=="));
        req.document_name = Some("a\nb".to_owned());
        assert_eq!(validate(req).unwrap_err().code, ErrorCode::BadRequest);
    }

    #[test]
    fn request_json_rejects_unknown_fields() {
        let ok: JobRequest = serde_json::from_value(json!({
            "content": {"type": "text", "text": "hi", "encoding": "gbk"}, "copies": 2
        }))
        .unwrap();
        assert_eq!(ok.copies, Some(2));
        let document: JobRequest = serde_json::from_value(json!({
            "content": {"type": "pdf", "data": "QQ=="},
            "options": {"paper": "a4", "duplex": "long_edge"}
        }))
        .unwrap();
        assert_eq!(document.content.content_type(), ContentType::Pdf);
        assert_eq!(
            document
                .options
                .as_ref()
                .and_then(|options| options.paper.as_deref()),
            Some("a4")
        );
        let image: JobRequest = serde_json::from_value(json!({
            "content": {"type": "image", "data": "QQ=="}
        }))
        .unwrap();
        assert_eq!(image.content.content_type(), ContentType::Image);
        let html: JobRequest = serde_json::from_value(json!({
            "content": {"type": "html", "html": "<p>hi</p>"}
        }))
        .unwrap();
        assert_eq!(html.content.content_type(), ContentType::Html);
        let mut raw_with_options = request(raw("QQ=="));
        raw_with_options.options = Some(PrintOptions {
            paper: Some("a4".to_owned()),
            ..Default::default()
        });
        assert_eq!(
            validate(raw_with_options).unwrap_err().code,
            ErrorCode::BadRequest
        );
        assert!(
            serde_json::from_value::<JobRequest>(json!({
                "content": {"type": "raw", "data": "QQ=="}, "extra": 1
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<JobRequest>(json!({
                "content": {"type": "raw", "data": "QQ==", "extra": 1}
            }))
            .is_err()
        );
        assert!(serde_json::from_value::<JobRequest>(json!({"content": {"type": "pdf"}})).is_err());
    }

    #[test]
    fn record_json_shape() {
        let record = JobRecord {
            id: "job_1".to_owned(),
            printer: "sys-3f9a1c0d2b7e".to_owned(),
            printer_name: "Gprinter GP-1134T".to_owned(),
            content_type: ContentType::Raw,
            document_name: DEFAULT_DOCUMENT_NAME.to_owned(),
            copies: 1,
            state: JobState::Failed,
            error: Some(AgentError::new(ErrorCode::PrinterOffline, "offline")),
            system_job_id: None,
            pages: None,
            tracking: false,
            spooler: None,
            thumbnail: false,
            output: None,
            source: Source::Device {
                device_id: "dev_1".to_owned(),
                device_name: "iPhone".to_owned(),
            },
            created_at: "2026-12-16T08:00:00.123Z".to_owned(),
            updated_at: "2026-12-16T08:00:00.456Z".to_owned(),
        };
        assert_eq!(
            serde_json::to_value(&record).unwrap(),
            json!({
                "id": "job_1",
                "printer": "sys-3f9a1c0d2b7e",
                "printerName": "Gprinter GP-1134T",
                "contentType": "raw",
                "documentName": "oneosx print job",
                "copies": 1,
                "state": "failed",
                "error": {"code": "printer_offline", "message": "offline"},
                "tracking": false,
                "source": {"kind": "device", "deviceId": "dev_1", "deviceName": "iPhone"},
                "createdAt": "2026-12-16T08:00:00.123Z",
                "updatedAt": "2026-12-16T08:00:00.456Z"
            })
        );
        assert_eq!(
            serde_json::to_value(Source::Local).unwrap(),
            json!({"kind": "local"})
        );
    }
}

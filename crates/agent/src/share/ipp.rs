//! The IPP side of shared printers: the operations IPP Everywhere, AirPrint
//! and Mopria clients use (PWG 5100.14, as `ippeveprinter` implements
//! them), the printer description and the mapping of IPP jobs to agent
//! jobs.

use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use super::raster;
use crate::agent::{Inner, lock};
use crate::error::{AgentError, ErrorCode};
use crate::ipp::codec::{self, Attribute, Group, Message, Value, group};
use crate::ipp::printer::parse_media_name;
use crate::job::{JobContent, JobRecord, JobRequest, JobState, Source};
use crate::model::{
    Capabilities, ColorMode, CommandLanguage, Duplex, Orientation, Paper, PaperSize, PrintOptions,
    PrinterState, PrinterStatus, Scale, StatusDetail,
};
use crate::printers::Printer;

mod op {
    pub const PRINT_JOB: u16 = 0x0002;
    pub const VALIDATE_JOB: u16 = 0x0004;
    pub const CREATE_JOB: u16 = 0x0005;
    pub const SEND_DOCUMENT: u16 = 0x0006;
    pub const CANCEL_JOB: u16 = 0x0008;
    pub const GET_JOB_ATTRIBUTES: u16 = 0x0009;
    pub const GET_JOBS: u16 = 0x000A;
    pub const GET_PRINTER_ATTRIBUTES: u16 = 0x000B;
    pub const CANCEL_MY_JOBS: u16 = 0x0039;
    pub const CLOSE_JOB: u16 = 0x003B;
    pub const IDENTIFY_PRINTER: u16 = 0x003C;
    pub const SUPPORTED: &[u16] = &[
        PRINT_JOB,
        VALIDATE_JOB,
        CREATE_JOB,
        SEND_DOCUMENT,
        CANCEL_JOB,
        GET_JOB_ATTRIBUTES,
        GET_JOBS,
        GET_PRINTER_ATTRIBUTES,
        CANCEL_MY_JOBS,
        CLOSE_JOB,
        IDENTIFY_PRINTER,
    ];
}

mod status {
    pub const OK: u16 = 0x0000;
    pub const OK_IGNORED: u16 = 0x0001;
    pub const BAD_REQUEST: u16 = 0x0400;
    pub const NOT_POSSIBLE: u16 = 0x0404;
    pub const NOT_FOUND: u16 = 0x0406;
    pub const TOO_LARGE: u16 = 0x0408;
    pub const FORMAT_NOT_SUPPORTED: u16 = 0x040A;
    pub const ATTRIBUTES_NOT_SUPPORTED: u16 = 0x040B;
    pub const CHARSET_NOT_SUPPORTED: u16 = 0x040D;
    pub const COMPRESSION_NOT_SUPPORTED: u16 = 0x040F;
    pub const FORMAT_ERROR: u16 = 0x0411;
    pub const INTERNAL: u16 = 0x0500;
    pub const OPERATION_NOT_SUPPORTED: u16 = 0x0501;
    pub const VERSION_NOT_SUPPORTED: u16 = 0x0503;
    pub const BUSY: u16 = 0x0507;
    pub const MULTIPLE_DOCUMENTS: u16 = 0x0509;
}

/// Group tag of attributes the printer did not apply.
const UNSUPPORTED_GROUP: u8 = 0x05;
/// Out-of-band values.
const OUT_OF_BAND_UNSUPPORTED: u8 = 0x10;
const OUT_OF_BAND_UNKNOWN: u8 = 0x12;
const OUT_OF_BAND_NO_VALUE: u8 = 0x13;
/// The one output bin reported.
const OUTPUT_BIN: &str = "face-down";

/// `printer-make-and-model`, the Bonjour `ty` and `product`.
pub(super) const MAKE_AND_MODEL: &str = "oneosx Print Agent";
const DEFAULT_JOB_NAME: &str = "Shared print job";
const MAX_COPIES: i32 = crate::job::MAX_COPIES as i32;
/// A Create-Job waits this long for its document.
const INCOMING_TIMEOUT: Duration = Duration::from_secs(60);
/// IPP jobs remembered; the oldest finished ones are forgotten first.
const MAX_JOBS: usize = 256;
/// Media margins of document printers in hundredths of millimetres (1/6
/// inch, the common non-printable border); label printers print to the
/// edge.
const DOCUMENT_MARGIN: i32 = 423;

/// Document formats, in `document-format-supported` order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    /// `application/octet-stream`: detected from the data.
    Auto,
    Pdf,
    Jpeg,
    Pwg,
    Urf,
}

const FORMATS: [(&str, Format); 5] = [
    ("application/octet-stream", Format::Auto),
    ("application/pdf", Format::Pdf),
    ("image/jpeg", Format::Jpeg),
    ("image/pwg-raster", Format::Pwg),
    ("image/urf", Format::Urf),
];

impl Format {
    /// The concrete format of `data`.
    fn detect(self, data: &[u8]) -> Result<Format, Failure> {
        if self != Format::Auto {
            return Ok(self);
        }
        if data.starts_with(b"%PDF") {
            Ok(Format::Pdf)
        } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
            Ok(Format::Jpeg)
        } else if data.starts_with(raster::PWG_SYNC) {
            Ok(Format::Pwg)
        } else if data.starts_with(raster::URF_MAGIC) {
            Ok(Format::Urf)
        } else {
            Err(Failure::new(
                status::FORMAT_NOT_SUPPORTED,
                "the document is not PDF, JPEG, PWG raster or Apple raster",
            ))
        }
    }
}

/// `print-scaling` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scaling {
    Auto,
    AutoFit,
    Fill,
    Fit,
    None,
}

const SCALINGS: [(&str, Scaling); 5] = [
    ("auto", Scaling::Auto),
    ("auto-fit", Scaling::AutoFit),
    ("fill", Scaling::Fill),
    ("fit", Scaling::Fit),
    ("none", Scaling::None),
];

/// Job template attributes the client asked for.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Ticket {
    copies: Option<u16>,
    duplex: Option<Duplex>,
    color: Option<ColorMode>,
    media_mm: Option<(f32, f32)>,
    orientation: Option<Orientation>,
    scaling: Option<Scaling>,
    pages: Option<String>,
}

/// An IPP error answer.
#[derive(Debug)]
struct Failure {
    status: u16,
    message: String,
    unsupported: Vec<Attribute>,
}

impl Failure {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            unsupported: Vec::new(),
        }
    }
}

impl From<AgentError> for Failure {
    fn from(error: AgentError) -> Self {
        let status = match error.code {
            ErrorCode::InvalidDocument => status::FORMAT_ERROR,
            ErrorCode::TooManyPages | ErrorCode::PayloadTooLarge => status::TOO_LARGE,
            ErrorCode::UnsupportedOption
            | ErrorCode::InvalidPageRange
            | ErrorCode::MediaRequired => status::ATTRIBUTES_NOT_SUPPORTED,
            ErrorCode::DocumentsNotSupported => status::FORMAT_NOT_SUPPORTED,
            ErrorCode::PrinterNotFound => status::NOT_FOUND,
            ErrorCode::QueueFull => status::BUSY,
            _ => status::INTERNAL,
        };
        Self::new(status, error.message)
    }
}

/// A successful answer: `status` is `successful-ok` or
/// `successful-ok-ignored-or-substituted-attributes`.
struct Answer {
    status: u16,
    groups: Vec<Group>,
}

impl Answer {
    fn ok(groups: Vec<Group>) -> Self {
        Self {
            status: status::OK,
            groups,
        }
    }

    /// `groups`, plus the attributes the printer ignores.
    fn ignoring(unsupported: Vec<Attribute>, mut groups: Vec<Group>) -> Self {
        if unsupported.is_empty() {
            return Self::ok(groups);
        }
        groups.push(Group {
            tag: UNSUPPORTED_GROUP,
            attributes: unsupported,
        });
        Self {
            status: status::OK_IGNORED,
            groups,
        }
    }
}

// ---------------------------------------------------------------------------
// Job table
// ---------------------------------------------------------------------------

/// What an IPP job reports.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct JobStatus {
    pub state: i32,
    pub reasons: Vec<&'static str>,
    pub message: Option<String>,
}

impl JobStatus {
    fn new(state: i32, reason: &'static str) -> Self {
        Self {
            state,
            reasons: vec![reason],
            message: None,
        }
    }

    fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    fn canceled() -> Self {
        Self::new(7, "job-canceled-by-user")
    }

    fn aborted(message: impl Into<String>) -> Self {
        Self::new(8, "aborted-by-system").with_message(message)
    }

    fn is_completed(&self) -> bool {
        self.state >= 7
    }
}

/// The IPP view of an agent job: queued is pending, sending and tracked
/// submitted jobs are processing, untracked submitted and printed jobs are
/// completed, failed and expired jobs are aborted.
pub(super) fn record_status(record: &JobRecord) -> JobStatus {
    let message = record.error.as_ref().map(|error| error.message.clone());
    match record.state {
        JobState::Queued => JobStatus::new(3, "none"),
        JobState::Sending => JobStatus::new(5, "job-printing"),
        JobState::Submitted if record.tracking => JobStatus::new(5, "job-printing"),
        JobState::Submitted | JobState::Printed => JobStatus::new(9, "job-completed-successfully"),
        JobState::Canceled => JobStatus::canceled(),
        JobState::Failed | JobState::Expired => JobStatus {
            message,
            ..JobStatus::new(8, "aborted-by-system")
        },
    }
}

enum Stage {
    /// Created by Create-Job; waits for its document.
    Incoming {
        ticket: Ticket,
        /// A document sent with `last-document` false.
        document: Option<(Format, Bytes)>,
        deadline: Instant,
    },
    /// The document is being decoded and submitted.
    Converting {
        canceled: bool,
    },
    /// An agent job; `last` is its last known status, kept for when the
    /// agent forgot the record.
    Submitted {
        job: String,
        last: JobStatus,
    },
    Ended(JobStatus),
}

struct Entry {
    id: i32,
    printer: String,
    client: IpAddr,
    user: String,
    name: String,
    created: Instant,
    processing: Option<Instant>,
    completed: Option<Instant>,
    stage: Stage,
}

impl Entry {
    fn status(&mut self, inner: &Inner) -> JobStatus {
        let status = match &mut self.stage {
            Stage::Incoming { .. } => JobStatus::new(3, "job-incoming"),
            Stage::Converting { .. } => JobStatus::new(5, "job-transforming"),
            Stage::Submitted { job, last } => {
                if let Some(record) = inner.job(job) {
                    *last = record_status(&record);
                }
                last.clone()
            }
            Stage::Ended(status) => status.clone(),
        };
        let now = Instant::now();
        if status.state >= 5 {
            self.processing.get_or_insert(now);
        }
        if status.is_completed() {
            self.completed.get_or_insert(now);
        }
        status
    }

    fn is_active(&self) -> bool {
        matches!(
            self.stage,
            Stage::Incoming { .. } | Stage::Converting { .. }
        )
    }
}

/// IPP jobs of every shared printer. Lock order: this → the agent's job
/// store (never the other way round).
pub(crate) struct Jobs {
    next_id: i32,
    entries: VecDeque<Entry>,
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            next_id: 1,
            entries: VecDeque::new(),
        }
    }
}

impl Jobs {
    fn insert(&mut self, mut entry: Entry) -> i32 {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).unwrap_or(1);
        entry.id = id;
        while self.entries.len() >= MAX_JOBS {
            match self.entries.iter().position(|e| !e.is_active()) {
                Some(index) => {
                    self.entries.remove(index);
                }
                None => break,
            }
        }
        self.entries.push_back(entry);
        id
    }

    /// Aborts Create-Job jobs whose document never came.
    pub(super) fn expire(&mut self, now: Instant) {
        for entry in &mut self.entries {
            if let Stage::Incoming { deadline, .. } = entry.stage
                && deadline <= now
            {
                entry.stage = Stage::Ended(JobStatus::aborted(
                    "no document arrived for the job in time",
                ));
            }
        }
    }

    /// A job of `client` on `printer`; others' jobs do not exist for it.
    fn find(&mut self, id: i32, client: IpAddr, printer: &str) -> Option<&mut Entry> {
        self.entries
            .iter_mut()
            .find(|e| e.id == id && e.client == client && e.printer == printer)
    }
}

// ---------------------------------------------------------------------------
// Printer description
// ---------------------------------------------------------------------------

/// A paper as advertised: PWG keyword and size in hundredths of mm.
#[derive(Debug, Clone, PartialEq)]
struct Media {
    keyword: String,
    x: i32,
    y: i32,
}

/// What a shared printer offers, derived from its capabilities.
#[derive(Debug, Clone)]
pub(super) struct Description {
    pub color: bool,
    pub duplex: bool,
    pub dpi: u32,
    /// Label and receipt printers (a command language is set).
    pub label: bool,
    /// `urn:uuid:…`, stable per install and printer.
    pub uuid: String,
    documents: bool,
    custom_paper: bool,
    media: Vec<Media>,
    default_media: usize,
}

/// Well-known PWG media names and their sizes in millimetres.
const WELL_KNOWN_MEDIA: &[(&str, f32, f32)] = &[
    ("iso_a3_297x420mm", 297.0, 420.0),
    ("iso_a4_210x297mm", 210.0, 297.0),
    ("iso_a5_148x210mm", 148.0, 210.0),
    ("iso_a6_105x148mm", 105.0, 148.0),
    ("iso_b5_176x250mm", 176.0, 250.0),
    ("jis_b5_182x257mm", 182.0, 257.0),
    ("na_letter_8.5x11in", 215.9, 279.4),
    ("na_legal_8.5x14in", 215.9, 355.6),
    ("na_executive_7.25x10.5in", 184.15, 266.7),
    ("na_ledger_11x17in", 279.4, 431.8),
    ("na_index-4x6_4x6in", 101.6, 152.4),
    ("na_5x7_5x7in", 127.0, 177.8),
    ("iso_dl_110x220mm", 110.0, 220.0),
    ("iso_c5_162x229mm", 162.0, 229.0),
    ("na_number-10_4.125x9.5in", 104.775, 241.3),
    ("jpn_hagaki_100x148mm", 100.0, 148.0),
];

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() <= 1.0
}

/// The PWG 5101.1 keyword of a paper: its id when that is one, a well-known
/// name, else a custom name with its size.
fn media_keyword(paper: &Paper) -> String {
    if let Some(name) = parse_media_name(&paper.id)
        && near(name.size.width_mm(), paper.width_mm)
        && near(name.size.height_mm(), paper.height_mm)
    {
        return paper.id.clone();
    }
    if let Some((name, _, _)) = WELL_KNOWN_MEDIA
        .iter()
        .find(|(_, w, h)| (w - paper.width_mm).abs() <= 0.5 && (h - paper.height_mm).abs() <= 0.5)
    {
        return (*name).to_owned();
    }
    let mm = |v: f32| {
        let text = format!("{v:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    let size = format!("{}x{}mm", mm(paper.width_mm), mm(paper.height_mm));
    format!("custom_{size}_{size}")
}

/// Hundredths of a millimetre.
fn hundredths(mm: f32) -> i32 {
    (mm * 100.0).round() as i32
}

impl Description {
    pub(super) fn new(
        printer: &Printer,
        capabilities: Option<Capabilities>,
        install_id: &str,
    ) -> Self {
        let documents = capabilities.as_ref().is_some_and(|c| c.documents);
        let capabilities = capabilities.unwrap_or_else(|| Capabilities {
            documents: false,
            papers: Vec::new(),
            default_paper: None,
            custom_paper: false,
            trays: Vec::new(),
            duplex: false,
            color: false,
            dpi: None,
        });
        let mut media: Vec<Media> = Vec::new();
        let mut default_media = 0;
        for paper in &capabilities.papers {
            if !(paper.width_mm > 0.0 && paper.height_mm > 0.0) {
                continue;
            }
            let keyword = media_keyword(paper);
            if capabilities.default_paper.as_deref() == Some(paper.id.as_str()) {
                default_media = media
                    .iter()
                    .position(|m| m.keyword == keyword)
                    .unwrap_or(media.len());
            }
            if !media.iter().any(|m| m.keyword == keyword) {
                media.push(Media {
                    keyword,
                    x: hundredths(paper.width_mm),
                    y: hundredths(paper.height_mm),
                });
            }
        }
        if media.is_empty() {
            media.push(Media {
                keyword: "iso_a4_210x297mm".to_owned(),
                x: 21000,
                y: 29700,
            });
        }
        let label = printer.profile.language != CommandLanguage::None;
        let dpi = capabilities
            .dpi
            .map(u32::from)
            .or(label.then_some(u32::from(printer.profile.dpi)))
            .filter(|dpi| *dpi > 0)
            .unwrap_or(300);
        Self {
            color: capabilities.color,
            duplex: capabilities.duplex,
            dpi,
            label,
            uuid: printer_uuid(install_id, &printer.id),
            documents,
            custom_paper: capabilities.custom_paper,
            default_media: default_media.min(media.len() - 1),
            media,
        }
    }

    /// `urf-supported` and the Bonjour `URF` key.
    pub(super) fn urf(&self) -> Vec<String> {
        let mut urf = vec![
            "V1.4".to_owned(),
            "CP1".to_owned(),
            "PQ4".to_owned(),
            format!("RS{}", self.dpi),
            "W8".to_owned(),
        ];
        if self.color {
            urf.push("SRGB24".to_owned());
        }
        if self.duplex {
            urf.push("DM1".to_owned());
        }
        urf
    }

    pub(super) fn formats() -> impl Iterator<Item = &'static str> {
        FORMATS.iter().map(|(mime, _)| *mime)
    }

    fn sides(&self) -> &'static [&'static str] {
        if self.duplex {
            &["one-sided", "two-sided-long-edge", "two-sided-short-edge"]
        } else {
            &["one-sided"]
        }
    }

    fn color_modes(&self) -> &'static [&'static str] {
        if self.color {
            &["auto", "monochrome", "color"]
        } else {
            &["auto", "monochrome"]
        }
    }

    fn raster_types(&self) -> &'static [&'static str] {
        if self.color {
            &["black_1", "sgray_8", "srgb_8"]
        } else {
            &["black_1", "sgray_8"]
        }
    }

    fn margin(&self) -> i32 {
        if self.label { 0 } else { DOCUMENT_MARGIN }
    }

    /// Size in millimetres of a size the client named, when printable.
    fn accepts_size(&self, x: i32, y: i32) -> Option<(f32, f32)> {
        if x <= 0 || y <= 0 {
            return None;
        }
        let known = self
            .media
            .iter()
            .any(|m| (m.x - x).abs() <= 100 && (m.y - y).abs() <= 100);
        (known || self.custom_paper).then(|| (x as f32 / 100.0, y as f32 / 100.0))
    }

    fn media_size(&self, keyword: &str) -> Option<(f32, f32)> {
        if let Some(media) = self.media.iter().find(|m| m.keyword == keyword) {
            return Some((media.x as f32 / 100.0, media.y as f32 / 100.0));
        }
        let name = parse_media_name(keyword)?;
        self.accepts_size(name.size.x, name.size.y)
    }
}

/// `urn:uuid:` of a version-5-style UUID from the install id and the
/// printer id.
fn printer_uuid(install_id: &str, printer: &str) -> String {
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::new()
        .chain_update(b"oneosx shared printer|")
        .chain_update(install_id.as_bytes())
        .chain_update(b"|")
        .chain_update(printer.as_bytes())
        .finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0F) | 0x50;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    let hex = crate::ids::hex(&bytes);
    format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// `printer-state` and `printer-state-reasons`.
fn printer_state(status: &PrinterStatus) -> (i32, Vec<&'static str>) {
    let mut reasons: Vec<&'static str> = Vec::new();
    for detail in &status.details {
        let reason = match detail {
            StatusDetail::PaperOut => "media-empty-error",
            StatusDetail::PaperJam => "media-jam-error",
            StatusDetail::DoorOpen => "door-open-error",
            StatusDetail::UserIntervention => "other-error",
            StatusDetail::WorkOffline | StatusDetail::NotAvailable | StatusDetail::Unreachable => {
                "offline-error"
            }
        };
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
    let state = match status.state {
        PrinterState::Ready | PrinterState::Unknown => 3,
        PrinterState::Busy => 4,
        PrinterState::Paused => {
            reasons.push("paused");
            5
        }
        PrinterState::Offline => {
            if reasons.is_empty() {
                reasons.push("offline-error");
            }
            5
        }
        PrinterState::Error => {
            if reasons.is_empty() {
                reasons.push("other-error");
            }
            5
        }
    };
    if reasons.is_empty() {
        reasons.push("none");
    }
    (state, reasons)
}

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

fn kw(value: &str) -> Value {
    Value::Keyword(value.to_owned())
}

fn one(name: &str, value: Value) -> Attribute {
    Attribute::new(name, value)
}

fn many(name: &str, values: impl IntoIterator<Item = Value>) -> Attribute {
    Attribute::with_values(name, values.into_iter().collect())
}

fn keywords<'a>(name: &str, values: impl IntoIterator<Item = &'a str>) -> Attribute {
    many(name, values.into_iter().map(kw))
}

fn text(value: &str) -> Value {
    Value::Text(value.to_owned())
}

fn dpi(dpi: u32) -> Value {
    let dpi = i32::try_from(dpi).unwrap_or(i32::MAX);
    Value::Resolution {
        x: dpi,
        y: dpi,
        units: codec::DOTS_PER_INCH,
    }
}

/// An RFC 2579 `DateAndTime` in UTC.
pub(super) fn date_time(at: std::time::SystemTime) -> Value {
    let at = time::OffsetDateTime::from(at);
    let year = u16::try_from(at.year()).unwrap_or(0).to_be_bytes();
    Value::DateTime([
        year[0],
        year[1],
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        (at.millisecond() / 100) as u8,
        b'+',
        0,
        0,
    ])
}

fn media_size(x: i32, y: i32) -> Value {
    Value::Collection(vec![
        one("x-dimension", Value::Integer(x)),
        one("y-dimension", Value::Integer(y)),
    ])
}

fn media_col(media: &Media, margin: i32) -> Value {
    Value::Collection(vec![
        one("media-size", media_size(media.x, media.y)),
        one("media-bottom-margin", Value::Integer(margin)),
        one("media-left-margin", Value::Integer(margin)),
        one("media-right-margin", Value::Integer(margin)),
        one("media-top-margin", Value::Integer(margin)),
        one("media-source", kw("auto")),
        one("media-type", kw("stationery")),
    ])
}

/// Attributes `names` asks for; `None` (absent) or a group name means all.
fn wanted(names: Option<&[String]>, name: &str) -> bool {
    names.is_none_or(|names| {
        names.iter().any(|n| {
            n == name
                || matches!(
                    n.as_str(),
                    "all"
                        | "printer-description"
                        | "job-template"
                        | "job-description"
                        | "job-status"
                )
        })
    })
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// Everything an operation needs.
pub(super) struct Context<'a> {
    pub inner: &'a Arc<Inner>,
    pub printer: Printer,
    pub description: Description,
    pub client: IpAddr,
    /// `ipp://<Host>/ipp/print/<id>`.
    pub printer_uri: String,
    /// `http://<Host>`.
    pub http_base: String,
    /// When sharing started, as an IPP `dateTime`.
    pub up_since_date: Value,
    pub location: String,
    pub up_since: Instant,
    pub jobs: &'a std::sync::Mutex<Jobs>,
}

struct Request<'a> {
    message: &'a Message,
    data: Bytes,
}

impl Request<'_> {
    fn operation(&self, name: &str) -> Option<&Value> {
        self.message
            .attribute(group::OPERATION, name)
            .and_then(|a| a.values.first())
    }

    fn operation_str(&self, name: &str) -> Option<&str> {
        self.operation(name).and_then(Value::as_str)
    }

    fn job_attributes(&self) -> impl Iterator<Item = &Attribute> {
        self.message
            .groups
            .iter()
            .filter(|g| g.tag == group::JOB)
            .flat_map(|g| g.attributes.iter())
    }

    fn requested(&self) -> Option<Vec<String>> {
        self.message
            .attribute(group::OPERATION, "requested-attributes")
            .map(|a| {
                a.values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
    }

    fn user(&self) -> String {
        clean_name(self.operation_str("requesting-user-name"), "anonymous")
    }

    fn job_name(&self) -> String {
        clean_name(
            self.operation_str("job-name")
                .or_else(|| self.operation_str("document-name")),
            DEFAULT_JOB_NAME,
        )
    }

    fn fidelity(&self) -> bool {
        self.operation("ipp-attribute-fidelity") == Some(&Value::Boolean(true))
    }

    /// `job-id`, or the last segment of `job-uri`.
    fn job_id(&self) -> Result<i32, Failure> {
        if let Some(Value::Integer(id)) = self.operation("job-id") {
            return Ok(*id);
        }
        self.operation_str("job-uri")
            .and_then(|uri| uri.rsplit('/').next())
            .and_then(|id| id.parse().ok())
            .ok_or_else(|| Failure::new(status::BAD_REQUEST, "job-id is required"))
    }

    /// `document-format` (default `application/octet-stream`) and
    /// `compression` (only `none`).
    fn format(&self) -> Result<Format, Failure> {
        if let Some(compression) = self.operation_str("compression")
            && compression != "none"
        {
            return Err(Failure {
                unsupported: vec![one("compression", kw(compression))],
                ..Failure::new(
                    status::COMPRESSION_NOT_SUPPORTED,
                    format!("compression {compression:?} is not supported"),
                )
            });
        }
        let Some(mime) = self.operation_str("document-format") else {
            return Ok(Format::Auto);
        };
        FORMATS
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(mime))
            .map(|(_, format)| *format)
            .ok_or_else(|| Failure {
                unsupported: vec![one("document-format", Value::MimeType(mime.to_owned()))],
                ..Failure::new(
                    status::FORMAT_NOT_SUPPORTED,
                    format!("document format {mime:?} is not supported"),
                )
            })
    }
}

/// A name without control characters, at most 128 characters.
fn clean_name(name: Option<&str>, fallback: &str) -> String {
    let cleaned: String = name
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        fallback.to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// Reads the job template attributes; returns the ticket and the attributes
/// (or values) the printer does not support.
fn parse_ticket<'a>(
    attributes: impl Iterator<Item = &'a Attribute>,
    description: &Description,
) -> (Ticket, Vec<Attribute>) {
    let mut ticket = Ticket::default();
    let mut unsupported = Vec::new();
    for attribute in attributes {
        let first = attribute.values.first();
        let accepted = match (attribute.name.as_str(), first) {
            ("copies", Some(Value::Integer(n))) if (1..=MAX_COPIES).contains(n) => {
                ticket.copies = u16::try_from(*n).ok();
                true
            }
            ("sides", Some(value)) => match value.as_str() {
                Some(side) if description.sides().contains(&side) => {
                    ticket.duplex = Some(match side {
                        "two-sided-long-edge" => Duplex::LongEdge,
                        "two-sided-short-edge" => Duplex::ShortEdge,
                        _ => Duplex::Simplex,
                    });
                    true
                }
                _ => false,
            },
            ("print-color-mode", Some(value)) => match value.as_str() {
                Some(mode) if description.color_modes().contains(&mode) => {
                    ticket.color = match mode {
                        "color" => Some(ColorMode::Color),
                        "monochrome" => Some(ColorMode::Monochrome),
                        _ => None,
                    };
                    true
                }
                _ => false,
            },
            ("media", Some(value)) => {
                match value.as_str().and_then(|k| description.media_size(k)) {
                    Some(size) => {
                        ticket.media_mm = Some(size);
                        true
                    }
                    None => false,
                }
            }
            ("media-col", Some(Value::Collection(members))) => {
                match media_col_size(members, description) {
                    Ok(size) => {
                        if size.is_some() {
                            ticket.media_mm = size;
                        }
                        true
                    }
                    Err(()) => false,
                }
            }
            // Portrait is how documents come: PDF and JPEG pages keep their
            // own orientation unless landscape is asked for.
            ("orientation-requested", Some(Value::Enum(value))) => match value {
                3 => true,
                4 => {
                    ticket.orientation = Some(Orientation::Landscape);
                    true
                }
                _ => false,
            },
            ("output-bin", Some(value)) => value.as_str() == Some(OUTPUT_BIN),
            ("print-content-optimize" | "print-rendering-intent", Some(value)) => {
                value.as_str() == Some("auto")
            }
            ("print-scaling", Some(value)) => {
                match SCALINGS.iter().find(|(k, _)| Some(*k) == value.as_str()) {
                    Some((_, scaling)) => {
                        ticket.scaling = Some(*scaling);
                        true
                    }
                    None => false,
                }
            }
            ("print-quality", Some(Value::Enum(4))) => true,
            ("printer-resolution", Some(value)) => *value == dpi(description.dpi),
            ("page-ranges", Some(_)) => match page_ranges(&attribute.values) {
                Some(pages) => {
                    ticket.pages = Some(pages);
                    true
                }
                None => false,
            },
            ("multiple-document-handling", Some(value)) => matches!(
                value.as_str(),
                Some("separate-documents-collated-copies" | "single-document")
            ),
            ("finishings", Some(Value::Enum(3))) => true,
            (
                "copies"
                | "sides"
                | "print-color-mode"
                | "media"
                | "media-col"
                | "orientation-requested"
                | "output-bin"
                | "print-content-optimize"
                | "print-rendering-intent"
                | "print-scaling"
                | "print-quality"
                | "page-ranges"
                | "multiple-document-handling"
                | "finishings",
                _,
            ) => false,
            _ => {
                unsupported.push(one(
                    &attribute.name,
                    Value::OutOfBand(OUT_OF_BAND_UNSUPPORTED),
                ));
                continue;
            }
        };
        if !accepted {
            unsupported.push(attribute.clone());
        }
    }
    (ticket, unsupported)
}

/// Size from a `media-col`: `media-size` or `media-size-name`; `Ok(None)`
/// when it names none. Other members than `auto` sources are refused.
fn media_col_size(
    members: &[Attribute],
    description: &Description,
) -> Result<Option<(f32, f32)>, ()> {
    let member = |name: &str| {
        members
            .iter()
            .find(|m| m.name == name)
            .and_then(|m| m.values.first())
    };
    if let Some(source) = member("media-source")
        && source.as_str() != Some("auto")
    {
        return Err(());
    }
    if let Some(Value::Collection(size)) = member("media-size") {
        let dimension = |name: &str| {
            size.iter()
                .find(|m| m.name == name)
                .and_then(|m| m.values.first())
                .and_then(Value::as_int)
        };
        let (Some(x), Some(y)) = (dimension("x-dimension"), dimension("y-dimension")) else {
            return Err(());
        };
        return description.accepts_size(x, y).map(Some).ok_or(());
    }
    if let Some(name) = member("media-size-name").and_then(Value::as_str) {
        return description.media_size(name).map(Some).ok_or(());
    }
    Ok(None)
}

/// `page-ranges` as the agent's `pages` option (`1-3,5`).
fn page_ranges(values: &[Value]) -> Option<String> {
    let mut ranges = Vec::with_capacity(values.len());
    for value in values {
        let Value::Range { lower, upper } = value else {
            return None;
        };
        if *lower < 1 || lower > upper {
            return None;
        }
        ranges.push(if lower == upper {
            lower.to_string()
        } else {
            format!("{lower}-{upper}")
        });
    }
    (!ranges.is_empty()).then(|| ranges.join(","))
}

/// The agent job for a document. Decodes raster formats. Blocking.
fn job_request(
    printer: &str,
    name: &str,
    format: Format,
    data: &[u8],
    ticket: &Ticket,
    description: &Description,
) -> Result<JobRequest, AgentError> {
    let mut options = PrintOptions {
        duplex: ticket.duplex,
        color: ticket.color,
        pages: ticket.pages.clone(),
        ..PrintOptions::default()
    };
    let paper = |(width_mm, height_mm): (f32, f32)| PaperSize {
        width_mm,
        height_mm,
    };
    let scale = |image: bool| match ticket.scaling {
        Some(Scaling::None) => Some(Scale::Actual),
        Some(Scaling::Fit | Scaling::AutoFit) => Some(Scale::Fit),
        Some(Scaling::Fill) => Some(Scale::Fill),
        // Photos rarely carry their print size; they fit the paper.
        Some(Scaling::Auto) | None => image.then_some(Scale::Fit),
    };
    let content = match format {
        Format::Pdf | Format::Auto => {
            options.paper_size = ticket.media_mm.map(paper);
            options.orientation = ticket.orientation;
            options.scale = scale(false);
            JobContent::Pdf {
                data: STANDARD.encode(data),
            }
        }
        Format::Jpeg => {
            options.paper_size = ticket.media_mm.map(paper);
            options.orientation = ticket.orientation;
            options.scale = scale(true);
            JobContent::Image {
                data: STANDARD.encode(data),
            }
        }
        Format::Pwg | Format::Urf => {
            let decoded = if format == Format::Pwg {
                raster::pwg_to_pdf(data)?
            } else {
                raster::urf_to_pdf(data)?
            };
            // Rasters are already laid out on the client's paper (a
            // landscape raster prints on the same paper turned). A size the
            // printer has no paper for prints at actual size on the paper
            // the job asked for, else the printer's default, like a
            // printer printing on the paper it has loaded.
            let (w, h) = decoded.page_mm;
            let size = (w.min(h), w.max(h));
            options.paper_size = description
                .accepts_size(hundredths(size.0), hundredths(size.1))
                .or(ticket.media_mm)
                .map(paper);
            options.scale = Some(Scale::Actual);
            JobContent::Pdf {
                data: STANDARD.encode(&decoded.pdf),
            }
        }
    };
    Ok(JobRequest {
        printer: Some(printer.to_owned()),
        content,
        copies: ticket.copies,
        idempotency_key: None,
        document_name: Some(name.to_owned()),
        options: Some(options),
    })
}

impl Context<'_> {
    /// Answers one decoded request. Blocking (documents are decoded and
    /// printer capabilities may be read).
    pub(super) fn handle(&self, message: &Message, data: Bytes) -> Vec<u8> {
        let request = Request { message, data };
        let outcome = self.dispatch(&request);
        let (status, text, groups) = match outcome {
            Ok(answer) => (answer.status, None, answer.groups),
            Err(failure) => {
                tracing::info!(printer = %self.printer.id, client = %self.client, operation = message.code, status = failure.status, error = %failure.message, "shared printer refused an IPP request");
                let groups = if failure.unsupported.is_empty() {
                    Vec::new()
                } else {
                    vec![Group {
                        tag: UNSUPPORTED_GROUP,
                        attributes: failure.unsupported,
                    }]
                };
                (failure.status, Some(failure.message), groups)
            }
        };
        respond(
            message.version,
            message.request_id,
            status,
            text.as_deref(),
            groups,
        )
    }

    fn dispatch(&self, request: &Request<'_>) -> Result<Answer, Failure> {
        match request.message.code {
            op::PRINT_JOB => self.print_job(request),
            op::VALIDATE_JOB => self.validate_job(request),
            op::CREATE_JOB => self.create_job(request),
            op::SEND_DOCUMENT => self.send_document(request, true),
            op::CLOSE_JOB => self.send_document(request, false),
            op::CANCEL_JOB => self.cancel_job(request),
            op::CANCEL_MY_JOBS => self.cancel_my_jobs(),
            op::GET_JOB_ATTRIBUTES => self.get_job_attributes(request),
            op::GET_JOBS => self.get_jobs(request),
            op::IDENTIFY_PRINTER => {
                // Nothing can be shown, flashed or sounded at a shared
                // printer; the request is only logged.
                tracing::info!(printer = %self.printer.id, client = %self.client, "a client asked to identify the shared printer");
                Ok(Answer::ok(Vec::new()))
            }
            op::GET_PRINTER_ATTRIBUTES => Ok(Answer::ok(vec![Group {
                tag: group::PRINTER,
                attributes: self.printer_attributes(request.requested().as_deref()),
            }])),
            other => Err(Failure::new(
                status::OPERATION_NOT_SUPPORTED,
                format!("operation 0x{other:04x} is not supported"),
            )),
        }
    }

    fn ticket(&self, request: &Request<'_>) -> Result<(Ticket, Vec<Attribute>), Failure> {
        let (ticket, unsupported) = parse_ticket(request.job_attributes(), &self.description);
        if request.fidelity() && !unsupported.is_empty() {
            return Err(Failure {
                unsupported,
                ..Failure::new(
                    status::ATTRIBUTES_NOT_SUPPORTED,
                    "some job attributes are not supported",
                )
            });
        }
        if !self.description.documents {
            return Err(Failure::new(
                status::FORMAT_NOT_SUPPORTED,
                format!("{} does not accept documents", self.printer.name),
            ));
        }
        Ok((ticket, unsupported))
    }

    fn print_job(&self, request: &Request<'_>) -> Result<Answer, Failure> {
        let (ticket, unsupported) = self.ticket(request)?;
        let format = request.format()?;
        if request.data.is_empty() {
            return Err(Failure::new(
                status::BAD_REQUEST,
                "the request has no document",
            ));
        }
        let name = request.job_name();
        let record = self.submit(&name, format, &request.data, &ticket)?;
        let entry = Entry {
            id: 0,
            printer: self.printer.id.clone(),
            client: self.client,
            user: request.user(),
            name,
            created: Instant::now(),
            processing: None,
            completed: None,
            stage: Stage::Submitted {
                last: record_status(&record),
                job: record.id,
            },
        };
        let id = lock(self.jobs).insert(entry);
        Ok(Answer::ignoring(
            unsupported,
            vec![self.job_group(id, None)],
        ))
    }

    fn validate_job(&self, request: &Request<'_>) -> Result<Answer, Failure> {
        let (_, unsupported) = self.ticket(request)?;
        request.format()?;
        Ok(Answer::ignoring(unsupported, Vec::new()))
    }

    fn create_job(&self, request: &Request<'_>) -> Result<Answer, Failure> {
        let (ticket, unsupported) = self.ticket(request)?;
        let now = Instant::now();
        let entry = Entry {
            id: 0,
            printer: self.printer.id.clone(),
            client: self.client,
            user: request.user(),
            name: request.job_name(),
            created: now,
            processing: None,
            completed: None,
            stage: Stage::Incoming {
                ticket,
                document: None,
                deadline: now + INCOMING_TIMEOUT,
            },
        };
        let id = {
            let mut jobs = lock(self.jobs);
            jobs.expire(now);
            jobs.insert(entry)
        };
        Ok(Answer::ignoring(
            unsupported,
            vec![self.job_group(id, None)],
        ))
    }

    /// Send-Document (`with_data`) and Close-Job. The job prints once its
    /// last document arrived; one document per job.
    fn send_document(&self, request: &Request<'_>, with_data: bool) -> Result<Answer, Failure> {
        let id = request.job_id()?;
        let last = if with_data {
            match request.operation("last-document") {
                Some(Value::Boolean(last)) => *last,
                _ => {
                    return Err(Failure::new(
                        status::BAD_REQUEST,
                        "last-document is required",
                    ));
                }
            }
        } else {
            true
        };
        let format = if with_data && !request.data.is_empty() {
            Some(request.format()?)
        } else {
            None
        };
        let now = Instant::now();
        let (ticket, name, document) = {
            let mut jobs = lock(self.jobs);
            jobs.expire(now);
            let entry = jobs
                .find(id, self.client, &self.printer.id)
                .ok_or_else(|| Failure::new(status::NOT_FOUND, format!("no job {id}")))?;
            let Stage::Incoming {
                ticket,
                document,
                deadline,
            } = &mut entry.stage
            else {
                return Err(Failure::new(
                    status::NOT_POSSIBLE,
                    "the job is not waiting for a document",
                ));
            };
            if let Some(format) = format {
                if document.is_some() {
                    return Err(Failure::new(
                        status::MULTIPLE_DOCUMENTS,
                        "a job holds one document",
                    ));
                }
                *document = Some((format, request.data.clone()));
            }
            if !last {
                *deadline = now + INCOMING_TIMEOUT;
                drop(jobs);
                return Ok(Answer::ok(vec![self.job_group(id, None)]));
            }
            let ticket = ticket.clone();
            let document = document.take();
            let name = entry.name.clone();
            entry.stage = match document {
                Some(_) => Stage::Converting { canceled: false },
                None => Stage::Ended(JobStatus::aborted("the job has no document")),
            };
            (ticket, name, document)
        };
        let Some((format, data)) = document else {
            return Ok(Answer::ok(vec![self.job_group(id, None)]));
        };
        let submitted = self.submit(&name, format, &data, &ticket);
        drop(data);
        let mut jobs = lock(self.jobs);
        let Some(entry) = jobs.find(id, self.client, &self.printer.id) else {
            // Forgotten meanwhile: the agent job stands on its own.
            return submitted.map(|_| Answer::ok(Vec::new()));
        };
        let canceled = matches!(entry.stage, Stage::Converting { canceled: true });
        match submitted {
            Ok(record) if canceled => {
                if let Err(error) = self.inner.cancel_job(&record.id) {
                    tracing::warn!(job = %record.id, error = %error.message, "cannot cancel a shared printer job canceled while it was converted");
                }
                entry.stage = Stage::Ended(JobStatus::canceled());
            }
            Ok(record) => {
                entry.stage = Stage::Submitted {
                    last: record_status(&record),
                    job: record.id,
                };
            }
            Err(failure) => {
                entry.stage = Stage::Ended(if canceled {
                    JobStatus::canceled()
                } else {
                    JobStatus::aborted(failure.message.clone())
                });
                return Err(failure);
            }
        }
        drop(jobs);
        Ok(Answer::ok(vec![self.job_group(id, None)]))
    }

    /// Converts and queues a document as an agent job.
    fn submit(
        &self,
        name: &str,
        format: Format,
        data: &[u8],
        ticket: &Ticket,
    ) -> Result<JobRecord, Failure> {
        let format = format.detect(data)?;
        let request = job_request(
            &self.printer.id,
            name,
            format,
            data,
            ticket,
            &self.description,
        )?;
        let submitted = self.inner.submit_job(
            request,
            Source::Shared {
                client: self.client.to_string(),
            },
        )?;
        tracing::info!(job = %submitted.record.id, printer = %self.printer.id, client = %self.client, format = ?format, "shared printer job received");
        Ok(submitted.record)
    }

    fn cancel_job(&self, request: &Request<'_>) -> Result<Answer, Failure> {
        let id = request.job_id()?;
        let mut jobs = lock(self.jobs);
        let entry = jobs
            .find(id, self.client, &self.printer.id)
            .ok_or_else(|| Failure::new(status::NOT_FOUND, format!("no job {id}")))?;
        self.cancel_entry(entry)?;
        Ok(Answer::ok(Vec::new()))
    }

    fn cancel_entry(&self, entry: &mut Entry) -> Result<(), Failure> {
        match &mut entry.stage {
            Stage::Incoming { .. } => {
                entry.stage = Stage::Ended(JobStatus::canceled());
                Ok(())
            }
            Stage::Converting { canceled } => {
                *canceled = true;
                Ok(())
            }
            Stage::Submitted { job, last } => match self.inner.cancel_job(job) {
                Ok(record) => {
                    *last = record_status(&record);
                    Ok(())
                }
                Err(error) => Err(Failure::new(status::NOT_POSSIBLE, error.message)),
            },
            Stage::Ended(_) => Err(Failure::new(status::NOT_POSSIBLE, "the job has ended")),
        }
    }

    fn cancel_my_jobs(&self) -> Result<Answer, Failure> {
        let mut jobs = lock(self.jobs);
        for entry in jobs
            .entries
            .iter_mut()
            .filter(|e| e.client == self.client && e.printer == self.printer.id)
        {
            if !entry.status(self.inner).is_completed() {
                // A job already printing cannot be stopped; others are.
                let _ = self.cancel_entry(entry);
            }
        }
        Ok(Answer::ok(Vec::new()))
    }

    fn get_job_attributes(&self, request: &Request<'_>) -> Result<Answer, Failure> {
        let id = request.job_id()?;
        let requested = request.requested();
        let mut jobs = lock(self.jobs);
        jobs.expire(Instant::now());
        let entry = jobs
            .find(id, self.client, &self.printer.id)
            .ok_or_else(|| Failure::new(status::NOT_FOUND, format!("no job {id}")))?;
        let attributes = self.job_attributes(entry, requested.as_deref());
        Ok(Answer::ok(vec![Group {
            tag: group::JOB,
            attributes,
        }]))
    }

    fn get_jobs(&self, request: &Request<'_>) -> Result<Answer, Failure> {
        let which = request
            .operation_str("which-jobs")
            .unwrap_or("not-completed");
        let completed = match which {
            "not-completed" => Some(false),
            "completed" => Some(true),
            "all" => None,
            other => {
                return Err(Failure {
                    unsupported: vec![one("which-jobs", kw(other))],
                    ..Failure::new(
                        status::ATTRIBUTES_NOT_SUPPORTED,
                        format!("which-jobs {other:?} is not supported"),
                    )
                });
            }
        };
        let limit = match request.operation("limit") {
            Some(Value::Integer(n)) if *n > 0 => usize::try_from(*n).unwrap_or(usize::MAX),
            _ => usize::MAX,
        };
        let requested = request
            .requested()
            .unwrap_or_else(|| vec!["job-id".to_owned(), "job-uri".to_owned()]);
        // Clients only ever see their own jobs; `my-jobs` narrows them to
        // the requesting user's.
        let user =
            (request.operation("my-jobs") == Some(&Value::Boolean(true))).then(|| request.user());
        let mut jobs = lock(self.jobs);
        jobs.expire(Instant::now());
        let mut groups = Vec::new();
        // Newest first, like CUPS.
        for entry in jobs.entries.iter_mut().rev().filter(|e| {
            e.client == self.client
                && e.printer == self.printer.id
                && user.as_ref().is_none_or(|user| *user == e.user)
        }) {
            if groups.len() >= limit {
                break;
            }
            let done = entry.status(self.inner).is_completed();
            if completed.is_some_and(|wanted| wanted != done) {
                continue;
            }
            groups.push(Group {
                tag: group::JOB,
                attributes: self.job_attributes(entry, Some(&requested)),
            });
        }
        Ok(Answer::ok(groups))
    }

    /// The job group of an answer to a job creation or document request.
    fn job_group(&self, id: i32, requested: Option<&[String]>) -> Group {
        let fallback: Vec<String> = [
            "job-id",
            "job-uri",
            "job-state",
            "job-state-reasons",
            "job-state-message",
        ]
        .map(str::to_owned)
        .to_vec();
        let mut jobs = lock(self.jobs);
        let attributes = match jobs.find(id, self.client, &self.printer.id) {
            Some(entry) => self.job_attributes(entry, Some(requested.unwrap_or(&fallback))),
            None => vec![one("job-id", Value::Integer(id))],
        };
        Group {
            tag: group::JOB,
            attributes,
        }
    }

    fn up_time(&self, at: Instant) -> i32 {
        let seconds = at.saturating_duration_since(self.up_since).as_secs() + 1;
        i32::try_from(seconds).unwrap_or(i32::MAX)
    }

    fn job_attributes(&self, entry: &mut Entry, requested: Option<&[String]>) -> Vec<Attribute> {
        let status = entry.status(self.inner);
        let time = |at: Option<Instant>| match at {
            Some(at) => Value::Integer(self.up_time(at)),
            None => Value::OutOfBand(OUT_OF_BAND_NO_VALUE),
        };
        let mut all = vec![
            one("job-id", Value::Integer(entry.id)),
            one(
                "job-uri",
                Value::Uri(format!("{}/{}", self.printer_uri, entry.id)),
            ),
            one("job-printer-uri", Value::Uri(self.printer_uri.clone())),
            one("job-name", Value::Name(entry.name.clone())),
            one("job-originating-user-name", Value::Name(entry.user.clone())),
            one("job-state", Value::Enum(status.state)),
            keywords("job-state-reasons", status.reasons.iter().copied()),
            one("time-at-creation", time(Some(entry.created))),
            one("time-at-processing", time(entry.processing)),
            one("time-at-completed", time(entry.completed)),
            one(
                "job-printer-up-time",
                Value::Integer(self.up_time(Instant::now())),
            ),
            one(
                "number-of-documents",
                Value::Integer(i32::from(matches!(
                    entry.stage,
                    Stage::Submitted { .. } | Stage::Converting { .. }
                ))),
            ),
        ];
        if let Some(message) = &status.message {
            all.push(one("job-state-message", text(message)));
        }
        all.retain(|a| wanted(requested, &a.name));
        all
    }

    fn printer_attributes(&self, requested: Option<&[String]>) -> Vec<Attribute> {
        let d = &self.description;
        let (state, reasons) = printer_state(&self.printer.status);
        let default_media = &d.media[d.default_media];
        let margin = d.margin();
        let queued = self
            .inner
            .job_list(None)
            .iter()
            .filter(|job| {
                job.printer == self.printer.id
                    && matches!(job.state, JobState::Queued | JobState::Sending)
            })
            .count();
        let up_time = self.up_time(Instant::now());
        let range = |lower: i32, upper: i32| Value::Range { lower, upper };
        let mut all = vec![
            one("charset-configured", Value::Charset("utf-8".to_owned())),
            many(
                "charset-supported",
                ["utf-8", "us-ascii"].map(|c| Value::Charset(c.to_owned())),
            ),
            keywords("compression-supported", ["none"]),
            one("copies-default", Value::Integer(1)),
            one("copies-supported", range(1, MAX_COPIES)),
            one("color-supported", Value::Boolean(d.color)),
            one(
                "document-format-default",
                Value::MimeType(FORMATS[0].0.to_owned()),
            ),
            many(
                "document-format-supported",
                Description::formats().map(|f| Value::MimeType(f.to_owned())),
            ),
            one(
                "generated-natural-language-supported",
                Value::NaturalLanguage("en".to_owned()),
            ),
            keywords("ipp-features-supported", ["ipp-everywhere"]),
            keywords("ipp-versions-supported", ["1.0", "1.1", "2.0"]),
            keywords(
                "job-creation-attributes-supported",
                [
                    "copies",
                    "media",
                    "media-col",
                    "multiple-document-handling",
                    "orientation-requested",
                    "page-ranges",
                    "print-color-mode",
                    "print-quality",
                    "print-scaling",
                    "printer-resolution",
                    "sides",
                ],
            ),
            one("job-ids-supported", Value::Boolean(true)),
            one(
                "jpeg-k-octets-supported",
                range(0, (super::MAX_REQUEST_BYTES / 1024) as i32),
            ),
            one("jpeg-x-dimension-supported", range(1, 65535)),
            one("jpeg-y-dimension-supported", range(1, 65535)),
            one("media-bottom-margin-supported", Value::Integer(margin)),
            one("media-left-margin-supported", Value::Integer(margin)),
            one("media-right-margin-supported", Value::Integer(margin)),
            one("media-top-margin-supported", Value::Integer(margin)),
            many(
                "media-col-database",
                d.media.iter().map(|m| media_col(m, margin)),
            ),
            one("media-col-default", media_col(default_media, margin)),
            one("media-col-ready", media_col(default_media, margin)),
            keywords(
                "media-col-supported",
                [
                    "media-bottom-margin",
                    "media-left-margin",
                    "media-right-margin",
                    "media-size",
                    "media-size-name",
                    "media-source",
                    "media-top-margin",
                    "media-type",
                ],
            ),
            one("media-default", kw(&default_media.keyword)),
            keywords("media-ready", [default_media.keyword.as_str()]),
            many(
                "media-size-supported",
                d.media.iter().map(|m| media_size(m.x, m.y)),
            ),
            one("media-source-default", kw("auto")),
            keywords("media-source-supported", ["auto"]),
            keywords(
                "media-supported",
                d.media.iter().map(|m| m.keyword.as_str()),
            ),
            one("media-type-default", kw("stationery")),
            keywords("media-type-supported", ["stationery"]),
            one(
                "multiple-document-handling-default",
                kw("separate-documents-collated-copies"),
            ),
            keywords(
                "multiple-document-handling-supported",
                ["separate-documents-collated-copies", "single-document"],
            ),
            one("multiple-document-jobs-supported", Value::Boolean(false)),
            one(
                "multiple-operation-time-out",
                Value::Integer(INCOMING_TIMEOUT.as_secs() as i32),
            ),
            one(
                "natural-language-configured",
                Value::NaturalLanguage("en".to_owned()),
            ),
            many(
                "operations-supported",
                op::SUPPORTED.iter().map(|o| Value::Enum(i32::from(*o))),
            ),
            one("orientation-requested-default", Value::Enum(3)),
            many("orientation-requested-supported", [3, 4].map(Value::Enum)),
            one("page-ranges-supported", Value::Boolean(true)),
            one("pdl-override-supported", kw("attempted")),
            one("print-color-mode-default", kw("auto")),
            keywords(
                "print-color-mode-supported",
                d.color_modes().iter().copied(),
            ),
            one("print-quality-default", Value::Enum(4)),
            many("print-quality-supported", [Value::Enum(4)]),
            one("print-scaling-default", kw("auto")),
            keywords("print-scaling-supported", SCALINGS.iter().map(|(k, _)| *k)),
            one(
                "printer-device-id",
                text("MFG:oneosx;MDL:Print Agent;CMD:PDF,JPEG,PWGRaster,URF;"),
            ),
            keywords("printer-get-attributes-supported", ["document-format"]),
            one("printer-info", text(&self.printer.name)),
            one("printer-is-accepting-jobs", Value::Boolean(d.documents)),
            keywords("printer-kind", [if d.label { "label" } else { "document" }]),
            one("printer-location", text(&self.location)),
            one("printer-make-and-model", text(MAKE_AND_MODEL)),
            one("printer-more-info", Value::Uri(self.more_info())),
            one("printer-name", Value::Name(self.printer.name.clone())),
            one("printer-resolution-default", dpi(d.dpi)),
            many("printer-resolution-supported", [dpi(d.dpi)]),
            one("printer-state", Value::Enum(state)),
            keywords("printer-state-reasons", reasons),
            one("printer-up-time", Value::Integer(up_time)),
            many(
                "printer-uri-supported",
                [Value::Uri(self.printer_uri.clone())],
            ),
            one("printer-uuid", Value::Uri(d.uuid.clone())),
            many("pwg-raster-document-resolution-supported", [dpi(d.dpi)]),
            one("pwg-raster-document-sheet-back", kw("normal")),
            keywords(
                "pwg-raster-document-type-supported",
                d.raster_types().iter().copied(),
            ),
            one(
                "queued-job-count",
                Value::Integer(i32::try_from(queued).unwrap_or(i32::MAX)),
            ),
            one("sides-default", kw("one-sided")),
            keywords("sides-supported", d.sides().iter().copied()),
            keywords("uri-authentication-supported", ["none"]),
            keywords("uri-security-supported", ["none"]),
            many("urf-supported", d.urf().iter().map(|u| kw(u))),
            keywords(
                "which-jobs-supported",
                ["completed", "not-completed", "all"],
            ),
            // Required by PWG 5100.12 and 5100.14; the agent has no
            // finisher, output bins, identification or supply levels to
            // report, so these name the single neutral value.
            one("finishings-default", Value::Enum(3)),
            many("finishings-supported", [Value::Enum(3)]),
            one("output-bin-default", kw(OUTPUT_BIN)),
            keywords("output-bin-supported", [OUTPUT_BIN]),
            one("identify-actions-default", kw("display")),
            keywords("identify-actions-supported", ["display"]),
            one("preferred-attributes-supported", Value::Boolean(false)),
            one("multiple-operation-time-out-action", kw("abort-job")),
            keywords("overrides-supported", ["document-number", "pages"]),
            one("print-content-optimize-default", kw("auto")),
            keywords("print-content-optimize-supported", ["auto"]),
            one("print-rendering-intent-default", kw("auto")),
            keywords("print-rendering-intent-supported", ["auto"]),
            one(
                "printer-config-change-date-time",
                self.up_since_date.clone(),
            ),
            one("printer-config-change-time", Value::Integer(1)),
            one("printer-state-change-date-time", self.up_since_date.clone()),
            one("printer-state-change-time", Value::Integer(1)),
            one(
                "printer-geo-location",
                Value::OutOfBand(OUT_OF_BAND_UNKNOWN),
            ),
            many(
                "printer-icons",
                [Value::Uri(format!(
                    "{}{}",
                    self.http_base,
                    super::ICON_PATH
                ))],
            ),
            one("printer-organization", text("")),
            one("printer-organizational-unit", text("")),
            // One supply of unknown kind and level (RFC 3805: -2).
            one(
                "printer-supply",
                Value::OctetString(
                    b"index=1;class=other;type=other;unit=percent;maxcapacity=-2;level=-2;"
                        .to_vec(),
                ),
            ),
            one("printer-supply-description", text("Supplies")),
            one("printer-supply-info-uri", Value::Uri(self.more_info())),
            one("pages-per-minute", Value::Integer(1)),
        ];
        if d.color {
            all.push(one("pages-per-minute-color", Value::Integer(1)));
        }
        all.retain(|a| wanted(requested, &a.name));
        all
    }

    fn more_info(&self) -> String {
        format!("{}/m/", self.http_base)
    }
}

/// Checks the version and the leading operation attributes every request
/// carries (RFC 8011 section 4.1.4).
pub(super) fn check_request(message: &Message) -> Result<(), (u16, &'static str)> {
    if !matches!(message.version.0, 1 | 2) {
        return Err((
            status::VERSION_NOT_SUPPORTED,
            "IPP 1.x and 2.x are supported",
        ));
    }
    if message.request_id == 0 {
        return Err((status::BAD_REQUEST, "request-id must not be 0"));
    }
    let operation = message
        .groups
        .first()
        .filter(|g| g.tag == group::OPERATION)
        .map(|g| g.attributes.as_slice())
        .unwrap_or_default();
    let [charset, language, rest @ ..] = operation else {
        return Err((
            status::BAD_REQUEST,
            "attributes-charset and attributes-natural-language must come first",
        ));
    };
    if charset.name != "attributes-charset" || language.name != "attributes-natural-language" {
        return Err((
            status::BAD_REQUEST,
            "attributes-charset and attributes-natural-language must come first",
        ));
    }
    let charset = charset.values.first().and_then(Value::as_str).unwrap_or("");
    if !charset.eq_ignore_ascii_case("utf-8") && !charset.eq_ignore_ascii_case("us-ascii") {
        return Err((status::CHARSET_NOT_SUPPORTED, "only utf-8 is supported"));
    }
    if !rest
        .iter()
        .any(|a| a.name == "printer-uri" || a.name == "job-uri")
    {
        return Err((status::BAD_REQUEST, "printer-uri or job-uri is required"));
    }
    Ok(())
}

/// An answer that is only a status (unknown printer, malformed request).
pub(super) fn status_only(
    version: (u8, u8),
    request_id: u32,
    status: u16,
    message: &str,
) -> Vec<u8> {
    respond(version, request_id, status, Some(message), Vec::new())
}

pub(super) const NOT_FOUND: u16 = status::NOT_FOUND;
pub(super) const BAD_REQUEST: u16 = status::BAD_REQUEST;

fn respond(
    version: (u8, u8),
    request_id: u32,
    status: u16,
    message: Option<&str>,
    groups: Vec<Group>,
) -> Vec<u8> {
    let version = if matches!(version.0, 1 | 2) {
        version
    } else {
        (1, 1)
    };
    let mut operation = vec![
        one("attributes-charset", Value::Charset("utf-8".to_owned())),
        one(
            "attributes-natural-language",
            Value::NaturalLanguage("en".to_owned()),
        ),
    ];
    if let Some(message) = message {
        operation.push(one(
            "status-message",
            text(super::mdns::truncate(message, 255)),
        ));
    }
    let mut all = vec![Group {
        tag: group::OPERATION,
        attributes: operation,
    }];
    all.extend(groups);
    let response = Message {
        version,
        code: status,
        request_id,
        groups: all,
    };
    response.encode().unwrap_or_else(|err| {
        tracing::error!(error = %err, "cannot encode an IPP response");
        let fallback = Message {
            version,
            code: status::INTERNAL,
            request_id,
            groups: Vec::new(),
        };
        fallback.encode().unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn description(color: bool, duplex: bool) -> Description {
        let printer = crate::printers::Printer {
            id: "sys-0123456789abcdef".to_owned(),
            name: "Office".to_owned(),
            kind: crate::printers::PrinterKind::System,
            is_default: false,
            status: PrinterStatus::unknown(),
            profile: crate::model::PrinterProfile::default(),
            protocol: None,
            address: None,
            shared: true,
        };
        let paper = |id: &str, w, h| Paper {
            id: id.to_owned(),
            name: id.to_owned(),
            width_mm: w,
            height_mm: h,
        };
        Description::new(
            &printer,
            Some(Capabilities {
                documents: true,
                papers: vec![
                    paper("a4", 210.0, 297.0),
                    paper("na_letter_8.5x11in", 215.9, 279.4),
                    paper("label", 100.0, 150.0),
                ],
                default_paper: Some("label".to_owned()),
                custom_paper: false,
                trays: Vec::new(),
                duplex,
                color,
                dpi: Some(600),
            }),
            "00112233445566778899aabbccddeeff",
        )
    }

    #[test]
    fn papers_get_pwg_keywords() {
        let d = description(true, true);
        let keywords: Vec<&str> = d.media.iter().map(|m| m.keyword.as_str()).collect();
        assert_eq!(
            keywords,
            [
                "iso_a4_210x297mm",
                "na_letter_8.5x11in",
                "custom_100x150mm_100x150mm"
            ]
        );
        assert_eq!(d.default_media, 2);
        assert_eq!(d.media[1].x, 21590);
        assert_eq!(
            d.urf(),
            ["V1.4", "CP1", "PQ4", "RS600", "W8", "SRGB24", "DM1"]
        );
        assert_eq!(
            description(false, false).urf(),
            ["V1.4", "CP1", "PQ4", "RS600", "W8"]
        );
    }

    #[test]
    fn uuid_is_stable_and_well_formed() {
        let a = printer_uuid("install", "sys-1");
        assert_eq!(a, printer_uuid("install", "sys-1"));
        assert_ne!(a, printer_uuid("install", "sys-2"));
        let hex = a.strip_prefix("urn:uuid:").unwrap();
        assert_eq!(hex.len(), 36);
        assert_eq!(&hex[14..15], "5", "version 5");
    }

    #[test]
    fn ticket_maps_supported_values_and_reports_the_rest() {
        let d = description(false, true);
        let attributes = [
            one("copies", Value::Integer(2)),
            one("sides", kw("two-sided-short-edge")),
            one("print-color-mode", kw("color")),
            one("media", kw("iso_a4_210x297mm")),
            one("print-scaling", kw("fit")),
            one("orientation-requested", Value::Enum(4)),
            many(
                "page-ranges",
                [
                    Value::Range { lower: 1, upper: 3 },
                    Value::Range { lower: 5, upper: 5 },
                ],
            ),
            one("job-priority", Value::Integer(50)),
        ];
        let (ticket, unsupported) = parse_ticket(attributes.iter(), &d);
        assert_eq!(
            ticket,
            Ticket {
                copies: Some(2),
                duplex: Some(Duplex::ShortEdge),
                color: None,
                media_mm: Some((210.0, 297.0)),
                orientation: Some(Orientation::Landscape),
                scaling: Some(Scaling::Fit),
                pages: Some("1-3,5".to_owned()),
            }
        );
        assert_eq!(
            unsupported,
            [
                one("print-color-mode", kw("color")),
                one("job-priority", Value::OutOfBand(OUT_OF_BAND_UNSUPPORTED)),
            ]
        );
        let col = one(
            "media-col",
            Value::Collection(vec![one("media-size", media_size(10000, 15000))]),
        );
        let (ticket, unsupported) = parse_ticket([col].iter(), &d);
        assert_eq!(ticket.media_mm, Some((100.0, 150.0)));
        assert!(unsupported.is_empty());
        let odd = one(
            "media-col",
            Value::Collection(vec![one("media-size", media_size(5000, 5000))]),
        );
        assert_eq!(parse_ticket([odd].iter(), &d).1.len(), 1);
    }

    #[test]
    fn agent_job_states_map_to_ipp() {
        let record = |state: JobState, tracking: bool| JobRecord {
            id: "j".to_owned(),
            printer: "p".to_owned(),
            printer_name: "P".to_owned(),
            content_type: crate::job::ContentType::Pdf,
            document_name: "d".to_owned(),
            copies: 1,
            state,
            error: (state == JobState::Failed)
                .then(|| AgentError::new(ErrorCode::PrinterOffline, "offline")),
            system_job_id: None,
            pages: None,
            tracking,
            spooler: None,
            thumbnail: false,
            output: None,
            source: Source::Local,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let state = |s, t| record_status(&record(s, t)).state;
        assert_eq!(state(JobState::Queued, false), 3);
        assert_eq!(state(JobState::Sending, false), 5);
        assert_eq!(state(JobState::Submitted, true), 5);
        assert_eq!(state(JobState::Submitted, false), 9);
        assert_eq!(state(JobState::Printed, false), 9);
        assert_eq!(state(JobState::Canceled, false), 7);
        assert_eq!(state(JobState::Expired, false), 8);
        let failed = record_status(&record(JobState::Failed, false));
        assert_eq!(
            (failed.state, failed.message.as_deref()),
            (8, Some("offline"))
        );
    }

    #[test]
    fn printer_states_carry_reasons() {
        let status = |state, details| PrinterStatus {
            state,
            details,
            spooler_jobs: None,
        };
        assert_eq!(
            printer_state(&status(PrinterState::Ready, Vec::new())),
            (3, vec!["none"])
        );
        assert_eq!(
            printer_state(&status(PrinterState::Error, vec![StatusDetail::PaperOut])),
            (5, vec!["media-empty-error"])
        );
        assert_eq!(
            printer_state(&status(PrinterState::Offline, Vec::new())),
            (5, vec!["offline-error"])
        );
    }

    fn message(request_id: u32, attributes: Vec<Attribute>) -> Message {
        Message {
            version: (2, 0),
            code: op::GET_PRINTER_ATTRIBUTES,
            request_id,
            groups: vec![Group {
                tag: group::OPERATION,
                attributes,
            }],
        }
    }

    #[test]
    fn requests_need_an_id_the_leading_attributes_and_a_target() {
        let charset = one("attributes-charset", Value::Charset("utf-8".into()));
        let language = one(
            "attributes-natural-language",
            Value::NaturalLanguage("en".into()),
        );
        let uri = one(
            "printer-uri",
            Value::Uri("ipp://localhost/ipp/print/p".into()),
        );
        let ok = vec![charset.clone(), language.clone(), uri.clone()];
        assert_eq!(check_request(&message(1, ok.clone())), Ok(()));
        assert_eq!(
            check_request(&message(0, ok)).unwrap_err().0,
            status::BAD_REQUEST
        );
        assert_eq!(
            check_request(&message(1, vec![charset.clone(), language.clone()]))
                .unwrap_err()
                .0,
            status::BAD_REQUEST,
            "no printer-uri"
        );
        assert_eq!(
            check_request(&message(1, vec![language, charset, uri]))
                .unwrap_err()
                .0,
            status::BAD_REQUEST,
            "wrong order"
        );
    }

    #[test]
    fn date_time_is_rfc_2579_utc() {
        let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert_eq!(
            date_time(at),
            Value::DateTime([0x07, 0xE7, 11, 14, 22, 13, 20, 0, b'+', 0, 0])
        );
    }

    #[test]
    fn rasters_print_on_a_matching_paper_or_the_requested_one() {
        use super::raster::tests::pwg_header;
        use super::raster::{PWG_SYNC, Pixels};
        let d = description(false, false);
        // A white 4 x 6 in page at 72 dpi: no such paper, no custom sizes.
        let mut data = PWG_SYNC.to_vec();
        data.extend(pwg_header(Pixels::Gray8, 288, 432, 72));
        data.extend([255, 0x80, 175, 0x80]);
        let paper = |ticket: &Ticket| {
            let request = job_request("p", "n", Format::Pwg, &data, ticket, &d).unwrap();
            let options = request.options.unwrap();
            assert_eq!(options.scale, Some(Scale::Actual));
            options
                .paper_size
                .map(|size| (size.width_mm, size.height_mm))
        };
        assert_eq!(paper(&Ticket::default()), None, "the printer's default");
        let ticket = Ticket {
            media_mm: Some((210.0, 297.0)),
            ..Ticket::default()
        };
        assert_eq!(paper(&ticket), Some((210.0, 297.0)));
        // A 100 x 150 mm raster matches the label paper.
        let mut data = PWG_SYNC.to_vec();
        data.extend(pwg_header(Pixels::Gray8, 1181, 1772, 300));
        data.extend([
            255, 0x80, 255, 0x80, 255, 0x80, 255, 0x80, 255, 0x80, 255, 0x80, 235, 0x80,
        ]);
        let request = job_request("p", "n", Format::Pwg, &data, &ticket, &d).unwrap();
        let size = request.options.unwrap().paper_size.unwrap();
        assert!((size.width_mm - 100.0).abs() < 0.1 && (size.height_mm - 150.0).abs() < 0.1);
    }
}

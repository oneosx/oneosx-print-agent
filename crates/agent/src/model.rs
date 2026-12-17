//! Serializable types shared across modules and exposed over HTTP and IPC.
//! JSON uses camelCase field names and snake_case enum values.

use serde::{Deserialize, Deserializer, Serialize};

/// Language of the desktop UI and the native shell. Serialized as its BCP 47
/// tag (`ui/src/i18n/index.ts` `LANGUAGES`), unlike other enums.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UiLanguage {
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "zh-TW")]
    ZhTw,
    #[serde(rename = "en")]
    En,
    #[serde(rename = "ja")]
    Ja,
    #[serde(rename = "ko")]
    Ko,
    #[serde(rename = "es")]
    Es,
    #[serde(rename = "fr")]
    Fr,
    #[serde(rename = "de")]
    De,
    #[serde(rename = "pt-BR")]
    PtBr,
    #[serde(rename = "ru")]
    Ru,
    #[serde(rename = "vi")]
    Vi,
    #[serde(rename = "id")]
    Id,
}

/// For `Option<Option<T>>` update fields with `#[serde(default)]`: an absent
/// field stays `None` (unchanged), an explicit `null` becomes `Some(None)`.
pub fn deserialize_nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Command language a printer understands when fed raw bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandLanguage {
    Tspl,
    Zpl,
    Escpos,
    Cpcl,
    /// Not a label printer, or not configured yet. Raw and text jobs still
    /// work; label templates are refused.
    None,
}

/// How the agent talks to a printer: which command language, resolution
/// and text encoding. Configured per printer by the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrinterProfile {
    pub language: CommandLanguage,
    /// Dots per inch, 100..=600.
    pub dpi: u16,
    /// WHATWG encoding label used for text, e.g. `gbk`, `utf-8`.
    pub encoding: String,
    /// Loaded label or receipt stock. Required for document jobs that the
    /// agent rasterizes for this printer (network printers speaking a
    /// command language); `media_required` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<Media>,
    /// Per-printer correction applied to every job. Identity when absent.
    #[serde(default, skip_serializing_if = "Calibration::is_identity")]
    pub calibration: Calibration,
}

/// Corrects where and how a printer puts content on the media, so web pages
/// never compensate for one printer. Validated when a profile is saved
/// (`invalid_printer_config`): offsets -20..=20 mm, scales 90..=110 %,
/// darkness 0..=15, speed 1..=14.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Calibration {
    /// Positive moves content right.
    #[serde(default)]
    pub offset_x_mm: f32,
    /// Positive moves content down (away from the leading edge).
    #[serde(default)]
    pub offset_y_mm: f32,
    /// Horizontal stretch, percent. Rasterized and PDF output only.
    #[serde(default = "hundred")]
    pub scale_x_percent: f32,
    /// Vertical stretch, percent (feed accuracy). Rasterized and PDF output only.
    #[serde(default = "hundred")]
    pub scale_y_percent: f32,
    /// Print upside down.
    #[serde(default)]
    pub rotate180: bool,
    /// Print darkness 0..=15, command-language printers only. `None`: the
    /// printer's own setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub darkness: Option<u8>,
    /// Print speed in inches per second 1..=14, command-language printers
    /// only; clamped to what the language accepts. `None`: the printer's own
    /// setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<u8>,
}

fn hundred() -> f32 {
    100.0
}

impl Default for Calibration {
    fn default() -> Self {
        Self {
            offset_x_mm: 0.0,
            offset_y_mm: 0.0,
            scale_x_percent: 100.0,
            scale_y_percent: 100.0,
            rotate180: false,
            darkness: None,
            speed: None,
        }
    }
}

impl Calibration {
    pub fn is_identity(&self) -> bool {
        *self == Self::default()
    }

    /// Whether positions or sizes change (darkness and speed do not move
    /// content).
    pub fn moves_content(&self) -> bool {
        self.offset_x_mm != 0.0
            || self.offset_y_mm != 0.0
            || self.scale_x_percent != 100.0
            || self.scale_y_percent != 100.0
            || self.rotate180
    }
}

// Values are validated finite when a profile is saved, so equality is total.
impl Eq for Calibration {}

/// Label or receipt stock loaded in a direct-printing printer.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Media {
    /// Printable width, 10..=300 mm.
    pub width_mm: f32,
    /// Label height, 10..=2000 mm. `None`: continuous roll (receipts); the
    /// page is as long as its content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height_mm: Option<f32>,
    /// Gap between labels, 0..=20 mm. Ignored for continuous rolls.
    #[serde(default)]
    pub gap_mm: f32,
}

// Sizes are validated finite when a profile is saved, so equality is total.
impl Eq for Media {}

impl Default for PrinterProfile {
    /// Matches the most common Chinese thermal label printers (TSPL, 203 dpi,
    /// GBK built-in fonts), including the M1 acceptance device GP-1134T.
    fn default() -> Self {
        Self {
            language: CommandLanguage::Tspl,
            dpi: 203,
            encoding: "gbk".to_owned(),
            media: None,
            calibration: Calibration::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrinterState {
    Ready,
    Busy,
    Paused,
    Offline,
    Error,
    Unknown,
}

/// Why a printer is not ready, when the backend can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusDetail {
    PaperOut,
    PaperJam,
    DoorOpen,
    UserIntervention,
    WorkOffline,
    NotAvailable,
    Unreachable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrinterStatus {
    pub state: PrinterState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<StatusDetail>,
    /// Queued jobs in the OS spooler, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spooler_jobs: Option<u32>,
}

impl PrinterStatus {
    pub fn unknown() -> Self {
        Self {
            state: PrinterState::Unknown,
            details: Vec::new(),
            spooler_jobs: None,
        }
    }
}

/// Structured label rendered by the agent into the printer's command
/// language. Sizes are physical; the encoder converts them with the
/// printer's dpi.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelTemplate {
    /// Label stock width, 10..=200 mm.
    pub width_mm: f32,
    /// Label stock height, 10..=400 mm.
    pub height_mm: f32,
    /// Gap between labels, 0..=20 mm.
    #[serde(default = "default_gap_mm")]
    pub gap_mm: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub barcode: Option<Barcode>,
    /// Body text, one entry per line; long lines wrap. At most 50 entries.
    #[serde(default)]
    pub lines: Vec<String>,
}

fn default_gap_mm() -> f32 {
    3.0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Barcode {
    pub value: String,
    #[serde(default)]
    pub kind: BarcodeKind,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarcodeKind {
    #[default]
    Code128,
    Qrcode,
}

// ---------------------------------------------------------------------------
// Documents (M2)
// ---------------------------------------------------------------------------

/// Print settings for document content (pdf, image, html). Every field is
/// optional; absent means the printer driver's default. Refused with
/// `bad_request` on raw, text and label jobs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrintOptions {
    /// A paper id from the printer's capabilities. Exclusive with `paperSize`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper: Option<String>,
    /// A physical size; the agent picks the driver paper within 1 mm, else a
    /// custom size when the driver allows it, else `unsupported_option`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper_size: Option<PaperSize>,
    /// Absent: follows each page's aspect ratio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orientation: Option<Orientation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplex: Option<Duplex>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<ColorMode>,
    /// Default `actual`: 1:1, page origin at the paper's top-left corner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<Scale>,
    /// 1-based page ranges, e.g. `1-3,5`. Absent: all pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<String>,
    /// A tray id from the printer's capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tray: Option<String>,
    /// How grays become black and white when the agent converts a document
    /// for a 1-bit printer (label and receipt printers). Default `threshold`,
    /// which keeps barcodes and small text crisp. Has no effect where the
    /// printer or its driver handles grays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub halftone: Option<Halftone>,
    /// HTML only: snippet drawn in the top margin of every page. `{{page}}`
    /// and `{{pages}}` become the page number and count. At most 64 KiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// HTML only: like `header`, in the bottom margin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer: Option<String>,
    /// HTML only: page margins the body is laid out inside. Default 0 on
    /// every side, except 15 mm at the top with a header and at the bottom
    /// with a footer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margins_mm: Option<Margins>,
}

/// Page margins in millimetres, each 0..=100.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Margins {
    #[serde(default)]
    pub top: f32,
    #[serde(default)]
    pub right: f32,
    #[serde(default)]
    pub bottom: f32,
    #[serde(default)]
    pub left: f32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Halftone {
    /// Luminance below 50% prints black.
    #[default]
    Threshold,
    /// Floyd-Steinberg error diffusion; for photos.
    Dither,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaperSize {
    pub width_mm: f32,
    pub height_mm: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Orientation {
    Portrait,
    Landscape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Duplex {
    Simplex,
    LongEdge,
    ShortEdge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorMode {
    Color,
    Monochrome,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scale {
    /// 1:1. Content outside the printable area is cut by the printer.
    #[default]
    Actual,
    /// Shrink or enlarge to fit the printable area, keeping the aspect ratio.
    Fit,
    /// Cover the whole paper, keeping the aspect ratio; edges may be cut.
    Fill,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Paper {
    /// Stable per printer (Windows: the driver's paper number).
    pub id: String,
    /// Display name from the driver.
    pub name: String,
    pub width_mm: f32,
    pub height_mm: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tray {
    pub id: String,
    pub name: String,
}

/// What a printer supports for document jobs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    /// Whether pdf, image and html jobs are accepted. False for RAW TCP
    /// network printers until M3.
    pub documents: bool,
    pub papers: Vec<Paper>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_paper: Option<String>,
    /// Custom paper sizes (`paperSize` without a matching paper).
    pub custom_paper: bool,
    pub trays: Vec<Tray>,
    pub duplex: bool,
    pub color: bool,
    /// Default resolution in dots per inch, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi: Option<u16>,
}

/// Live state of a document in the OS spooler, shown while a job is
/// `submitted` and still tracked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpoolerJobStatus {
    Spooling,
    Queued,
    Printing,
    Paused,
    Error,
    Offline,
    PaperOut,
    UserIntervention,
    Blocked,
}

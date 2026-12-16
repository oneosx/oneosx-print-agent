//! Serializable types shared across modules and exposed over HTTP and IPC.
//! JSON uses camelCase field names and snake_case enum values.

use serde::{Deserialize, Serialize};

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
}

impl Default for PrinterProfile {
    /// Matches the most common Chinese thermal label printers (TSPL, 203 dpi,
    /// GBK built-in fonts), including the M1 acceptance device GP-1134T.
    fn default() -> Self {
        Self {
            language: CommandLanguage::Tspl,
            dpi: 203,
            encoding: "gbk".to_owned(),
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

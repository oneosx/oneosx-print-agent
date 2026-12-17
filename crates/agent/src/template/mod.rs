//! Print templates: a JSON layout (text, barcodes, lines, boxes, images,
//! tables) filled with data and turned into one self-contained HTML document
//! that the configured [`HtmlRenderer`](crate::render::HtmlRenderer) prints.
//!
//! The types mirror `ui/src/api.ts` ("Templates"); the HTML/CSS rules in
//! [`html`] are mirrored by the designer canvas, so keep both in sync.

mod barcode;
mod bind;
mod html;

use std::collections::HashSet;
use std::io::Cursor;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AgentError, ErrorCode};

pub use barcode::barcode_svg;
pub(crate) use html::render_html;

/// The only template format version.
pub const TEMPLATE_VERSION: u32 = 1;
/// Records (pages) one template job prints per copy.
pub(crate) const MAX_RECORDS: usize = 1000;
const MAX_ELEMENTS: usize = 500;
const MAX_ID_CHARS: usize = 64;
const MAX_NAME_CHARS: usize = 100;
const MAX_TEXT_CHARS: usize = 10_000;
const MAX_COLUMNS: usize = 20;
/// Decoded size of an embedded image.
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Images larger than this cannot be decoded safely.
const MAX_IMAGE_DIMENSION: u32 = 20_000;
const MAX_IMAGE_PIXELS: u64 = 100_000_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrintTemplate {
    /// Always [`TEMPLATE_VERSION`].
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub page: TemplatePage,
    /// Painted in order (later on top).
    pub elements: Vec<TemplateElement>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TemplatePage {
    pub width_mm: f64,
    /// `None`: continuous roll; the page is as long as its content.
    pub height_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<TemplateBackground>,
}

/// Underlay for pre-printed forms.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TemplateBackground {
    /// PNG or JPEG data URL.
    pub image: String,
    /// Designer display only, 0..=1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f64>,
    /// Also print it. Default false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub print: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontFamily {
    Sans,
    Serif,
    Mono,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarcodeSymbology {
    Code128,
    Code39,
    Code93,
    Codabar,
    Ean13,
    Ean8,
    Upca,
    Upce,
    Itf,
    Itf14,
    Qrcode,
    Datamatrix,
    Pdf417,
}

/// QR code error correction level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCorrection {
    L,
    M,
    Q,
    H,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerticalAlign {
    Top,
    Middle,
    Bottom,
}

/// What a text element does when its text does not fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextFit {
    Clip,
    Shrink,
    Grow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineDirection {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineStyle {
    Solid,
    Dashed,
    Dotted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFit {
    Contain,
    Cover,
    Fill,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableBorders {
    None,
    Rows,
    All,
}

/// Declares an element struct with the fields every element shares
/// (`ElementBase` in api.ts). `serde(flatten)` cannot be combined with
/// `deny_unknown_fields`, hence the macro.
macro_rules! element {
    (
        $(#[$meta:meta])*
        pub struct $name:ident { $($(#[$field_meta:meta])* pub $field:ident: $ty:ty,)* }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        pub struct $name {
            /// Unique in the template, 1..=64 chars.
            pub id: String,
            /// Designer layer name.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub name: Option<String>,
            pub x_mm: f64,
            pub y_mm: f64,
            pub width_mm: f64,
            pub height_mm: f64,
            /// Clockwise degrees around the box centre: 0, 90, 180 or 270.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub rotation: Option<u16>,
            /// Designer only.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub locked: Option<bool>,
            /// Never printed.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub hidden: Option<bool>,
            /// Data path; printed only when its value is truthy.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub visible_if: Option<String>,
            $($(#[$field_meta])* pub $field: $ty,)*
        }

        impl $name {
            fn base(&self) -> Base<'_> {
                Base {
                    id: &self.id,
                    x_mm: self.x_mm,
                    y_mm: self.y_mm,
                    width_mm: self.width_mm,
                    height_mm: self.height_mm,
                    rotation: self.rotation.unwrap_or(0),
                    hidden: self.hidden.unwrap_or(false),
                    visible_if: self.visible_if.as_deref(),
                }
            }
        }
    };
}

element! {
    pub struct TextElement {
        /// `{{path}}` placeholders are replaced with data.
        pub text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub font_family: Option<FontFamily>,
        /// 4..=200, default 10.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub font_size_pt: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bold: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub italic: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub underline: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub align: Option<TextAlign>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub vertical_align: Option<VerticalAlign>,
        /// 0.8..=3, default 1.2.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub line_height: Option<f64>,
        /// -2..=10, default 0.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub letter_spacing_mm: Option<f64>,
        /// Default true.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wrap: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fit: Option<TextFit>,
        /// `#rrggbb`, default black.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub color: Option<String>,
        /// `#rrggbb`, default none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub background: Option<String>,
    }
}

element! {
    pub struct BarcodeElement {
        pub symbology: BarcodeSymbology,
        /// Placeholders allowed.
        pub value: String,
        /// 1D only. Default true.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub show_text: Option<bool>,
        /// 4..=72, default 8.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text_size_pt: Option<f64>,
        /// QR code only, default M.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_correction: Option<ErrorCorrection>,
    }
}

element! {
    pub struct LineElement {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direction: Option<LineDirection>,
        /// 0.05..=10, default 0.3.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thickness_mm: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub style: Option<LineStyle>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub color: Option<String>,
    }
}

element! {
    pub struct RectElement {
        /// 0..=10, default 0.3; 0 draws no border.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub border_mm: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub style: Option<LineStyle>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fill: Option<String>,
        /// 0..=100, default 0.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub radius_mm: Option<f64>,
    }
}

element! {
    pub struct ImageElement {
        /// PNG/JPEG data URL, or a placeholder that resolves to one.
        pub src: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fit: Option<ImageFit>,
    }
}

element! {
    pub struct TableElement {
        /// Data path of the row array.
        pub rows: String,
        /// 1..=20 columns.
        pub columns: Vec<TableColumn>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub show_header: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub header_bold: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub font_family: Option<FontFamily>,
        /// 4..=72, default 9.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub font_size_pt: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub borders: Option<TableBorders>,
        /// Minimum row height: 0 (text height, the default) or 2..=100 mm.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub row_height_mm: Option<f64>,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TableColumn {
    /// Placeholders resolve against the record.
    pub header: String,
    /// Placeholders resolve against the row, plus `$index` and `$root.path`.
    pub value: String,
    /// 1..=1000 mm.
    pub width_mm: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<ColumnAlign>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TemplateElement {
    Text(TextElement),
    Barcode(BarcodeElement),
    Line(LineElement),
    Rect(RectElement),
    Image(ImageElement),
    Table(TableElement),
}

impl TemplateElement {
    fn base(&self) -> Base<'_> {
        match self {
            Self::Text(e) => e.base(),
            Self::Barcode(e) => e.base(),
            Self::Line(e) => e.base(),
            Self::Rect(e) => e.base(),
            Self::Image(e) => e.base(),
            Self::Table(e) => e.base(),
        }
    }
}

/// The fields every element shares, with defaults applied.
#[derive(Debug, Clone, Copy)]
struct Base<'a> {
    id: &'a str,
    x_mm: f64,
    y_mm: f64,
    width_mm: f64,
    height_mm: f64,
    rotation: u16,
    hidden: bool,
    visible_if: Option<&'a str>,
}

/// Argument of `render_barcode`: one barcode element's look.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BarcodeRequest {
    pub symbology: BarcodeSymbology,
    pub value: String,
    pub width_mm: f64,
    pub height_mm: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_text: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_size_pt: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_correction: Option<ErrorCorrection>,
}

/// Checks the structure and limits of `template` (not the data-dependent
/// parts: bound barcode values and bound image sources are checked when the
/// template is rendered). Errors: `invalid_template`, naming the element and
/// field.
pub fn validate(template: &PrintTemplate) -> Result<(), AgentError> {
    if template.version != TEMPLATE_VERSION {
        return Err(invalid(format!(
            "version must be {TEMPLATE_VERSION}, got {}",
            template.version
        )));
    }
    if let Some(name) = &template.name
        && name.chars().count() > MAX_NAME_CHARS
    {
        return Err(invalid(format!(
            "name must be at most {MAX_NAME_CHARS} characters"
        )));
    }
    let page = &template.page;
    range("page.widthMm", page.width_mm, 10.0, 1000.0)?;
    if let Some(height) = page.height_mm {
        range("page.heightMm", height, 10.0, 2000.0)?;
    }
    if let Some(background) = &page.background {
        validate_image_url(&background.image)
            .map_err(|reason| invalid(format!("page.background.image: {reason}")))?;
        if let Some(opacity) = background.opacity {
            range("page.background.opacity", opacity, 0.0, 1.0)?;
        }
    }
    if template.elements.len() > MAX_ELEMENTS {
        return Err(invalid(format!(
            "a template has at most {MAX_ELEMENTS} elements, got {}",
            template.elements.len()
        )));
    }
    let mut ids = HashSet::with_capacity(template.elements.len());
    for (index, element) in template.elements.iter().enumerate() {
        let base = element.base();
        let chars = base.id.chars().count();
        if !(1..=MAX_ID_CHARS).contains(&chars) {
            return Err(invalid(format!(
                "elements[{index}].id must be 1..={MAX_ID_CHARS} characters"
            )));
        }
        if !ids.insert(base.id) {
            return Err(invalid(format!(
                "element {:?}: id is used more than once",
                base.id
            )));
        }
        validate_element(element, base)
            .map_err(|reason| invalid(format!("element {:?}: {reason}", base.id)))?;
    }
    Ok(())
}

/// Field problems of one element, without the element id (added by the
/// caller).
fn validate_element(element: &TemplateElement, base: Base<'_>) -> Result<(), String> {
    field_range("xMm", base.x_mm, -1000.0, 2000.0)?;
    field_range("yMm", base.y_mm, -1000.0, 2000.0)?;
    field_range("widthMm", base.width_mm, 0.1, 2000.0)?;
    field_range("heightMm", base.height_mm, 0.1, 2000.0)?;
    if !matches!(base.rotation, 0 | 90 | 180 | 270) {
        return Err(format!(
            "rotation must be 0, 90, 180 or 270, got {}",
            base.rotation
        ));
    }
    match element {
        TemplateElement::Text(e) => {
            text_len("text", &e.text)?;
            optional_range("fontSizePt", e.font_size_pt, 4.0, 200.0)?;
            optional_range("lineHeight", e.line_height, 0.8, 3.0)?;
            optional_range("letterSpacingMm", e.letter_spacing_mm, -2.0, 10.0)?;
            optional_color("color", e.color.as_deref())?;
            optional_color("background", e.background.as_deref())?;
        }
        TemplateElement::Barcode(e) => {
            text_len("value", &e.value)?;
            optional_range("textSizePt", e.text_size_pt, 4.0, 72.0)?;
        }
        TemplateElement::Line(e) => {
            optional_range("thicknessMm", e.thickness_mm, 0.05, 10.0)?;
            optional_color("color", e.color.as_deref())?;
        }
        TemplateElement::Rect(e) => {
            optional_range("borderMm", e.border_mm, 0.0, 10.0)?;
            optional_range("radiusMm", e.radius_mm, 0.0, 100.0)?;
            optional_color("color", e.color.as_deref())?;
            optional_color("fill", e.fill.as_deref())?;
        }
        TemplateElement::Image(e) => {
            if !bind::has_placeholder(&e.src) {
                validate_image_url(&e.src).map_err(|reason| format!("src: {reason}"))?;
            }
        }
        TemplateElement::Table(e) => {
            if e.columns.is_empty() || e.columns.len() > MAX_COLUMNS {
                return Err(format!(
                    "columns must have 1..={MAX_COLUMNS} entries, got {}",
                    e.columns.len()
                ));
            }
            for (index, column) in e.columns.iter().enumerate() {
                text_len(&format!("columns[{index}].header"), &column.header)?;
                text_len(&format!("columns[{index}].value"), &column.value)?;
                field_range(
                    &format!("columns[{index}].widthMm"),
                    column.width_mm,
                    1.0,
                    1000.0,
                )?;
            }
            optional_range("fontSizePt", e.font_size_pt, 4.0, 72.0)?;
            if let Some(height) = e.row_height_mm
                && height != 0.0
            {
                field_range("rowHeightMm", height, 2.0, 100.0)
                    .map_err(|_| format!("rowHeightMm must be 0 or 2..=100, got {height}"))?;
            }
        }
    }
    Ok(())
}

fn range(field: &str, value: f64, min: f64, max: f64) -> Result<(), AgentError> {
    field_range(field, value, min, max).map_err(invalid)
}

fn field_range(field: &str, value: f64, min: f64, max: f64) -> Result<(), String> {
    if value.is_finite() && (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(format!("{field} must be {min}..={max}, got {value}"))
    }
}

fn optional_range(field: &str, value: Option<f64>, min: f64, max: f64) -> Result<(), String> {
    value.map_or(Ok(()), |value| field_range(field, value, min, max))
}

fn text_len(field: &str, text: &str) -> Result<(), String> {
    // Byte length bounds the character count from above.
    if text.len() > MAX_TEXT_CHARS && text.chars().count() > MAX_TEXT_CHARS {
        return Err(format!(
            "{field} must be at most {MAX_TEXT_CHARS} characters"
        ));
    }
    Ok(())
}

fn optional_color(field: &str, color: Option<&str>) -> Result<(), String> {
    match color {
        Some(color) if !is_color(color) => {
            Err(format!("{field} must be a #rrggbb colour, got {color:?}"))
        }
        _ => Ok(()),
    }
}

/// `#rrggbb` (either case).
fn is_color(color: &str) -> bool {
    let bytes = color.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

/// Checks that `url` is a PNG or JPEG data URL of at most 10 MB that
/// decodes. Returns the reason otherwise.
fn validate_image_url(url: &str) -> Result<(), String> {
    let (mime, data) = url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(','))
        .ok_or_else(|| "must be a data: URL (data:image/png;base64,…)".to_owned())?;
    let format = match mime.to_ascii_lowercase().as_str() {
        "image/png;base64" => image::ImageFormat::Png,
        "image/jpeg;base64" | "image/jpg;base64" => image::ImageFormat::Jpeg,
        _ => {
            return Err(format!(
                "only base64 PNG and JPEG data URLs are accepted, got data:{mime}"
            ));
        }
    };
    if data.len() / 4 * 3 > MAX_IMAGE_BYTES + 2 {
        return Err(format!(
            "the image must be at most {} MB",
            MAX_IMAGE_BYTES / 1024 / 1024
        ));
    }
    let bytes = STANDARD
        .decode(data)
        .map_err(|err| format!("invalid base64: {err}"))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "the image must be at most {} MB",
            MAX_IMAGE_BYTES / 1024 / 1024
        ));
    }
    let reader = image::ImageReader::with_format(Cursor::new(&bytes), format);
    let (width, height) = reader
        .into_dimensions()
        .map_err(|err| format!("cannot read the image: {err}"))?;
    if width == 0
        || height == 0
        || width > MAX_IMAGE_DIMENSION
        || height > MAX_IMAGE_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS
    {
        return Err(format!("image size {width}x{height} exceeds the limits"));
    }
    image::load_from_memory_with_format(&bytes, format)
        .map_err(|err| format!("cannot decode the image: {err}"))?;
    Ok(())
}

/// The records of a job's `data`: one page each. Absent data prints one
/// page with no data. Errors: `invalid_template` (not an object or an array
/// of objects), `empty_content` (an empty array), `too_many_pages`.
pub(crate) fn records(data: Option<&Value>) -> Result<Vec<&Value>, AgentError> {
    static NO_DATA: Value = Value::Null;
    match data {
        None | Some(Value::Null) => Ok(vec![&NO_DATA]),
        Some(record @ Value::Object(_)) => Ok(vec![record]),
        Some(Value::Array(records)) => {
            if records.is_empty() {
                return Err(AgentError::new(
                    ErrorCode::EmptyContent,
                    "data is an empty array: there is nothing to print",
                ));
            }
            if records.len() > MAX_RECORDS {
                return Err(AgentError::new(
                    ErrorCode::TooManyPages,
                    format!(
                        "data has {} records; at most {MAX_RECORDS} pages can be printed at once",
                        records.len()
                    ),
                ));
            }
            if let Some(index) = records.iter().position(|r| !r.is_object()) {
                return Err(invalid(format!("data[{index}] must be an object")));
            }
            Ok(records.iter().collect())
        }
        Some(_) => Err(invalid("data must be an object or an array of objects")),
    }
}

fn invalid(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::InvalidTemplate, message)
}

/// Font stacks of `fontFamily`; CJK fonts of every platform first.
const SANS_STACK: &str = r#""PingFang SC","Hiragino Sans GB","Microsoft YaHei","Noto Sans CJK SC","Noto Sans SC","Source Han Sans SC","WenQuanYi Micro Hei",Arial,Helvetica,sans-serif"#;
const SERIF_STACK: &str = r#""Songti SC","STSong","SimSun","Noto Serif CJK SC","Noto Serif SC","Source Han Serif SC",serif"#;
const MONO_STACK: &str =
    r#""SF Mono",Menlo,Consolas,"DejaVu Sans Mono","Noto Sans Mono CJK SC",monospace"#;

/// Escapes text for HTML content and quoted attribute values.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// A CSS/SVG number: at most 6 decimals, no trailing zeros, no `-0`.
fn num(value: f64) -> String {
    let mut text = format!("{value:.6}");
    if text.contains('.') {
        let trimmed = text.trim_end_matches('0').trim_end_matches('.').len();
        text.truncate(trimmed);
    }
    if text == "-0" {
        text.remove(0);
    }
    text
}

#[cfg(test)]
mod tests;

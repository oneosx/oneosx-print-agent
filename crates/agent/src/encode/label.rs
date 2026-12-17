//! Language-independent layout of [`LabelTemplate`]s.
//!
//! Validation, wrapping, block placement and overflow checks are shared by
//! every command language; a [`Dialect`] only writes the commands for
//! elements whose position and size are already decided. All four supported
//! languages use the same text metrics: a 24-dot glyph cell at multiplier 1,
//! 12 dots wide for ASCII and 24 dots for every other character (the
//! built-in Chinese fonts of TSPL, ESC/POS and CPCL printers).
//!
//! Calibration offsets are added here to every coordinate a dialect
//! receives, so all languages shift identically; rotation, darkness and
//! speed reach the dialect through [`Geometry`].

use std::fmt;

use super::TextEncoding;
use crate::error::{AgentError, ErrorCode};
use crate::model::{BarcodeKind, Calibration, LabelTemplate};

const MIN_WIDTH_MM: f32 = 10.0;
const MAX_WIDTH_MM: f32 = 200.0;
const MIN_HEIGHT_MM: f32 = 10.0;
const MAX_HEIGHT_MM: f32 = 400.0;
const MIN_GAP_MM: f32 = 0.0;
const MAX_GAP_MM: f32 = 20.0;
const MAX_COPIES: u16 = 100;
const MIN_DPI: u16 = 100;
const MAX_DPI: u16 = 600;
const MAX_TITLE_CHARS: usize = 200;
const MAX_LINES: usize = 50;
const MAX_LINE_CHARS: usize = 500;
const MAX_CODE128_CHARS: usize = 64;
const MAX_QR_CHARS: usize = 500;

/// Distance between the label edge and any content.
const MARGIN_MM: f64 = 3.0;
/// Vertical distance between the title, barcode and body blocks.
const BLOCK_GAP_MM: f64 = 2.0;
const CODE128_HEIGHT_MM: f64 = 12.0;
/// Room reserved below a Code128 barcode for its human readable text.
const CODE128_TEXT_MM: f64 = 3.0;
const CODE128_NARROW_MM: f64 = 0.25;
const QR_CELL_MM: f64 = 0.5;

/// Glyph height, and width of a full-width glyph, at multiplier 1.
pub(super) const GLYPH_DOTS: u32 = 24;
/// Width of an ASCII glyph at multiplier 1.
const ASCII_GLYPH_DOTS: u32 = 12;
/// Resolution at which the font multiplier is 1.
const BASE_DPI: f64 = 203.0;

/// Byte-mode capacity of QR versions 1..=40 at error correction level M.
const QR_BYTE_CAPACITY_M: [u16; 40] = [
    14, 26, 42, 62, 84, 106, 122, 152, 180, 213, 251, 287, 331, 362, 412, 450, 504, 560, 624, 666,
    711, 779, 857, 911, 997, 1059, 1125, 1190, 1264, 1370, 1452, 1538, 1628, 1722, 1809, 1911,
    1989, 2099, 2213, 2331,
];

/// Validated label size and job parameters, shared with the dialect.
#[derive(Debug, Clone, Copy)]
pub(super) struct Geometry {
    pub dpi: u16,
    pub width: Tenths,
    pub height: Tenths,
    pub gap: Tenths,
    pub width_dots: u32,
    pub height_dots: u32,
    pub copies: u16,
    /// Print upside down (calibration).
    pub rotate180: bool,
    /// Darkness 0..=15 and speed 1..=14 ips (calibration); `None` keeps the
    /// printer's setting.
    pub darkness: Option<u8>,
    pub speed: Option<u8>,
}

/// Writes the commands of one command language. Coordinates are dots from
/// the label's top-left corner; elements arrive top to bottom.
pub(super) trait Dialect {
    /// Narrowest Code128 module the language can print.
    const MIN_NARROW: u32 = 1;
    /// Widest Code128 module the language can print.
    const MAX_NARROW: u32 = u32::MAX;
    /// Tallest Code128 bars the language can print.
    const MAX_BAR_HEIGHT: u32 = u32::MAX;
    /// Largest QR module the language can print.
    const MAX_QR_CELL: u32 = u32::MAX;

    fn begin(&mut self, out: &mut Vec<u8>, geometry: &Geometry) -> Result<(), AgentError>;

    /// One row of sanitized, non-empty text in the 24-dot font scaled by
    /// `multiplier`, its top-left corner at (`x`, `y`).
    fn text(
        &mut self,
        out: &mut Vec<u8>,
        x: u32,
        y: u32,
        multiplier: u32,
        row: &str,
    ) -> Result<(), AgentError>;

    /// A Code128 symbol (printable ASCII value) with its human readable
    /// text below the bars.
    fn code128(
        &mut self,
        out: &mut Vec<u8>,
        x: u32,
        y: u32,
        bar_height: u32,
        narrow: u32,
        value: &str,
    ) -> Result<(), AgentError>;

    /// A QR code at error correction level M occupying `side` dots.
    fn qr(
        &mut self,
        out: &mut Vec<u8>,
        x: u32,
        y: u32,
        cell: u32,
        side: u32,
        value: &str,
    ) -> Result<(), AgentError>;

    fn end(&mut self, out: &mut Vec<u8>, geometry: &Geometry) -> Result<(), AgentError>;
}

/// Lays out `label` and writes it with `dialect`. `text` encodes string
/// literals; it also sizes QR codes by their encoded byte length.
///
/// `calibration` offsets move every element; an element that would start
/// before the label edge is placed at the edge (0), since commands cannot
/// address dots before it. Scale is not applied to native labels: fonts
/// and barcode modules come in whole dots.
pub(super) fn render<D: Dialect>(
    label: &LabelTemplate,
    copies: u16,
    dpi: u16,
    calibration: &Calibration,
    text: TextEncoding<'_>,
    dialect: &mut D,
) -> Result<Vec<u8>, AgentError> {
    let width = Tenths::validate("widthMm", label.width_mm, MIN_WIDTH_MM, MAX_WIDTH_MM)?;
    let height = Tenths::validate("heightMm", label.height_mm, MIN_HEIGHT_MM, MAX_HEIGHT_MM)?;
    let gap = Tenths::validate("gapMm", label.gap_mm, MIN_GAP_MM, MAX_GAP_MM)?;
    if !(1..=MAX_COPIES).contains(&copies) {
        return Err(invalid_label(format!(
            "copies must be between 1 and {MAX_COPIES} (got {copies})"
        )));
    }
    if !(MIN_DPI..=MAX_DPI).contains(&dpi) {
        return Err(invalid_label(format!(
            "printer dpi must be between {MIN_DPI} and {MAX_DPI} (got {dpi})"
        )));
    }

    let title = match &label.title {
        Some(title) => {
            let chars = title.chars().count();
            if chars > MAX_TITLE_CHARS {
                return Err(invalid_label(format!(
                    "title must be at most {MAX_TITLE_CHARS} characters (got {chars})"
                )));
            }
            sanitize(title)
        }
        None => String::new(),
    };
    if label.lines.len() > MAX_LINES {
        return Err(invalid_label(format!(
            "at most {MAX_LINES} lines are allowed (got {})",
            label.lines.len()
        )));
    }
    let mut lines = Vec::with_capacity(label.lines.len());
    for (index, line) in label.lines.iter().enumerate() {
        let chars = line.chars().count();
        if chars > MAX_LINE_CHARS {
            return Err(invalid_label(format!(
                "line {} must be at most {MAX_LINE_CHARS} characters (got {chars})",
                index + 1
            )));
        }
        lines.push(sanitize(line));
    }
    let barcode = match &label.barcode {
        Some(barcode) => Some(validate_barcode(&barcode.value, barcode.kind)?),
        None => None,
    };
    if title.is_empty() && barcode.is_none() && lines.iter().all(String::is_empty) {
        return Err(invalid_label(
            "label has no content: set a title, a barcode or at least one non-blank line",
        ));
    }

    let geometry = Geometry {
        dpi,
        width,
        height,
        gap,
        width_dots: dots(dpi, width.mm()),
        height_dots: dots(dpi, height.mm()),
        copies,
        rotate180: calibration.rotate180,
        darkness: calibration.darkness,
        speed: calibration.speed,
    };
    let mut layout = Layout::new(&geometry, calibration, dialect);
    layout
        .out
        .reserve(256 + title.len() + lines.iter().map(|line| line.len() + 48).sum::<usize>());
    layout.dialect.begin(&mut layout.out, &geometry)?;

    if !title.is_empty() {
        let rows = layout.wrap(Element::Title, &title, 2 * layout.multiplier)?;
        layout.text_block(
            rows.iter().map(|row| (Element::Title, row.as_str())),
            2 * layout.multiplier,
        )?;
    }
    match &barcode {
        Some(ValidBarcode::Code128(value)) => layout.code128(value)?,
        Some(ValidBarcode::Qr(value)) => layout.qr(value, text.encode(value)?.len())?,
        None => {}
    }
    let mut body = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let element = Element::Line(index + 1);
        if line.is_empty() {
            body.push((element, String::new()));
        } else {
            body.extend(
                layout
                    .wrap(element, line, layout.multiplier)?
                    .into_iter()
                    .map(|row| (element, row)),
            );
        }
    }
    layout.text_block(
        body.iter().map(|(element, row)| (*element, row.as_str())),
        layout.multiplier,
    )?;

    layout.dialect.end(&mut layout.out, &geometry)?;
    Ok(layout.out)
}

/// A non-negative millimetre value rounded to 0.1 mm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Tenths(u32);

impl Tenths {
    fn validate(field: &str, value: f32, min: f32, max: f32) -> Result<Self, AgentError> {
        if !value.is_finite() || value < min || value > max {
            return Err(invalid_label(format!(
                "{field} must be between {min} and {max} mm (got {value})"
            )));
        }
        // Bounded by `max` above, so the cast cannot truncate.
        Ok(Self((f64::from(value) * 10.0).round() as u32))
    }

    /// Rounds a size that was validated finite and non-negative elsewhere
    /// (printer profile media); out-of-range values saturate.
    pub(super) fn round(mm: f64) -> Self {
        Self((mm * 10.0).round().clamp(0.0, f64::from(u32::MAX)) as u32)
    }

    /// Rounds up, so a size derived from dots never cuts the last row.
    pub(super) fn ceil(mm: f64) -> Self {
        // Tolerates the float error of `dots * 25.4 / dpi` on whole tenths.
        Self((mm * 10.0 - 1e-6).ceil().clamp(0.0, f64::from(u32::MAX)) as u32)
    }

    pub(super) fn mm(self) -> f64 {
        f64::from(self.0) / 10.0
    }
}

impl fmt::Display for Tenths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (whole, tenth) = (self.0 / 10, self.0 % 10);
        if tenth == 0 {
            write!(f, "{whole}")
        } else {
            write!(f, "{whole}.{tenth}")
        }
    }
}

enum ValidBarcode {
    Code128(String),
    Qr(String),
}

fn validate_barcode(value: &str, kind: BarcodeKind) -> Result<ValidBarcode, AgentError> {
    match kind {
        BarcodeKind::Code128 => {
            if let Some(c) = value.chars().find(|c| !(' '..='~').contains(c)) {
                return Err(invalid_barcode(format!(
                    "code128 value contains '{}' (U+{:04X}); only printable ASCII is allowed",
                    c.escape_debug(),
                    u32::from(c)
                )));
            }
            let value = sanitize(value);
            if value.is_empty() || value.len() > MAX_CODE128_CHARS {
                return Err(invalid_barcode(format!(
                    "code128 value must be 1 to {MAX_CODE128_CHARS} characters (got {})",
                    value.len()
                )));
            }
            Ok(ValidBarcode::Code128(value))
        }
        BarcodeKind::Qrcode => {
            let chars = value.chars().count();
            if chars > MAX_QR_CHARS {
                return Err(invalid_barcode(format!(
                    "qrcode value must be 1 to {MAX_QR_CHARS} characters (got {chars})"
                )));
            }
            let value = sanitize(value);
            if value.is_empty() {
                return Err(invalid_barcode("qrcode value must not be blank"));
            }
            Ok(ValidBarcode::Qr(value))
        }
    }
}

/// Which template element a piece of content comes from, for messages.
#[derive(Debug, Clone, Copy)]
enum Element {
    Title,
    Barcode,
    Line(usize),
}

impl fmt::Display for Element {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Title => f.write_str("title"),
            Self::Barcode => f.write_str("barcode"),
            Self::Line(number) => write!(f, "line {number}"),
        }
    }
}

/// Places elements top to bottom inside the margins and hands them to the
/// dialect.
struct Layout<'d, D> {
    dialect: &'d mut D,
    dpi: u16,
    width: Tenths,
    height: Tenths,
    /// Body font multiplier; the title uses twice this.
    multiplier: u32,
    left: u32,
    printable_width: u32,
    /// Lowest dot row content may reach.
    bottom: u32,
    /// Next free dot row, or `None` before the first block.
    cursor: Option<u32>,
    /// Calibration offsets in dots.
    shift_x: i64,
    shift_y: i64,
    out: Vec<u8>,
}

impl<'d, D: Dialect> Layout<'d, D> {
    fn new(geometry: &Geometry, calibration: &Calibration, dialect: &'d mut D) -> Self {
        let dpi = geometry.dpi;
        let multiplier = ((f64::from(dpi) / BASE_DPI).round() as u32).max(1);
        let margin = dots(dpi, MARGIN_MM);
        let shift = |mm: f32| signed_dots(dpi, f64::from(mm));
        Self {
            dialect,
            dpi,
            width: geometry.width,
            height: geometry.height,
            multiplier,
            left: margin,
            printable_width: geometry.width_dots.saturating_sub(2 * margin),
            bottom: geometry.height_dots.saturating_sub(margin),
            cursor: None,
            shift_x: shift(calibration.offset_x_mm),
            shift_y: shift(calibration.offset_y_mm),
            out: Vec::new(),
        }
    }

    fn dots(&self, mm: f64) -> u32 {
        dots(self.dpi, mm)
    }

    /// Where an element laid out at (`x`, `y`) is written: shifted by the
    /// calibration offsets, never before the label edge.
    fn at(&self, x: u32, y: u32) -> (u32, u32) {
        let shifted = |value: u32, shift: i64| (i64::from(value) + shift).max(0) as u32;
        (shifted(x, self.shift_x), shifted(y, self.shift_y))
    }

    /// Top row of the next block.
    fn block_top(&self) -> u32 {
        match self.cursor {
            Some(cursor) => cursor + self.dots(BLOCK_GAP_MM),
            None => self.left,
        }
    }

    fn ensure_fits(&self, element: Element, bottom: u32) -> Result<(), AgentError> {
        if bottom <= self.bottom {
            return Ok(());
        }
        Err(overflow(format!(
            "{element} does not fit on a {} x {} mm label: content would reach {:.1} mm but the printable area ends at {:.1} mm",
            self.width,
            self.height,
            self.to_mm(bottom),
            self.to_mm(self.bottom)
        )))
    }

    fn to_mm(&self, dots: u32) -> f64 {
        f64::from(dots) * 25.4 / f64::from(self.dpi)
    }

    /// Wraps `text` into rows that fit the printable width at `multiplier`.
    fn wrap(
        &self,
        element: Element,
        text: &str,
        multiplier: u32,
    ) -> Result<Vec<String>, AgentError> {
        let ascii_width = ASCII_GLYPH_DOTS * multiplier;
        let widest = if text.is_ascii() {
            ascii_width
        } else {
            2 * ascii_width
        };
        if widest > self.printable_width {
            return Err(overflow(format!(
                "{element} does not fit on a {} x {} mm label: a character is {:.1} mm wide but the printable width is {:.1} mm",
                self.width,
                self.height,
                self.to_mm(widest),
                self.to_mm(self.printable_width)
            )));
        }
        Ok(wrap(text, self.printable_width, ascii_width))
    }

    /// Writes one text block; empty rows keep their vertical space.
    fn text_block<'a>(
        &mut self,
        rows: impl ExactSizeIterator<Item = (Element, &'a str)>,
        multiplier: u32,
    ) -> Result<(), AgentError> {
        if rows.len() == 0 {
            return Ok(());
        }
        let glyph_height = GLYPH_DOTS * multiplier;
        let pitch = glyph_height + (glyph_height + 2) / 4;
        let mut top = self.block_top();
        for (index, (element, row)) in rows.enumerate() {
            if index > 0 {
                top += pitch;
            }
            if row.is_empty() {
                continue;
            }
            self.ensure_fits(element, top + glyph_height)?;
            let (x, y) = self.at(self.left, top);
            self.dialect.text(&mut self.out, x, y, multiplier, row)?;
        }
        self.cursor = Some(top + glyph_height);
        Ok(())
    }

    fn code128(&mut self, value: &str) -> Result<(), AgentError> {
        // Start, data, checksum (11 modules each) and stop (13 modules).
        let modules = 11 * value.len() as u32 + 35;
        let preferred = self
            .dots(CODE128_NARROW_MM)
            .clamp(D::MIN_NARROW, D::MAX_NARROW);
        let narrow = if modules * preferred <= self.printable_width {
            preferred
        } else if modules * D::MIN_NARROW <= self.printable_width {
            D::MIN_NARROW
        } else {
            return Err(overflow(format!(
                "barcode does not fit on a {} x {} mm label: {} characters need {:.1} mm but the printable width is {:.1} mm",
                self.width,
                self.height,
                value.len(),
                self.to_mm(modules * D::MIN_NARROW),
                self.to_mm(self.printable_width)
            )));
        };
        let top = self.block_top();
        let bar_height = self.dots(CODE128_HEIGHT_MM).min(D::MAX_BAR_HEIGHT);
        let bottom = top + bar_height + self.dots(CODE128_TEXT_MM);
        self.ensure_fits(Element::Barcode, bottom)?;
        let (x, y) = self.at(self.left, top);
        self.dialect
            .code128(&mut self.out, x, y, bar_height, narrow, value)?;
        self.cursor = Some(bottom);
        Ok(())
    }

    fn qr(&mut self, value: &str, encoded_len: usize) -> Result<(), AgentError> {
        let Some(index) = QR_BYTE_CAPACITY_M
            .iter()
            .position(|&capacity| usize::from(capacity) >= encoded_len)
        else {
            return Err(invalid_barcode(format!(
                "qrcode value is {encoded_len} bytes long; at most {} fit in a QR code",
                QR_BYTE_CAPACITY_M[QR_BYTE_CAPACITY_M.len() - 1]
            )));
        };
        let cell = self.dots(QR_CELL_MM).max(2).min(D::MAX_QR_CELL);
        // Version v = index + 1 has 17 + 4v modules per side.
        let side = (17 + 4 * (index as u32 + 1)) * cell;
        if side > self.printable_width {
            return Err(overflow(format!(
                "barcode does not fit on a {} x {} mm label: the QR code is {:.1} mm wide but the printable width is {:.1} mm",
                self.width,
                self.height,
                self.to_mm(side),
                self.to_mm(self.printable_width)
            )));
        }
        let top = self.block_top();
        self.ensure_fits(Element::Barcode, top + side)?;
        let (x, y) = self.at(self.left, top);
        self.dialect.qr(&mut self.out, x, y, cell, side, value)?;
        self.cursor = Some(top + side);
        Ok(())
    }
}

/// Converts millimetres to dots, rounding to the nearest dot.
pub(super) fn dots(dpi: u16, mm: f64) -> u32 {
    // Inputs are bounded (≤ 2000 mm, ≤ 600 dpi), so the cast cannot truncate.
    (mm * f64::from(dpi) / 25.4).round() as u32
}

/// Converts a signed distance (calibration offsets, ±20 mm) to dots.
pub(super) fn signed_dots(dpi: u16, mm: f64) -> i64 {
    (mm * f64::from(dpi) / 25.4).round() as i64
}

/// Display width of `c` in dots: ASCII is narrow, everything else is a
/// full-width glyph (exact for GBK, where every non-ASCII character is a
/// double-byte glyph; conservative for other encodings).
fn char_width(c: char, ascii_width: u32) -> u32 {
    if c.is_ascii() {
        ascii_width
    } else {
        2 * ascii_width
    }
}

/// Greedy wrap of a sanitized, non-empty `text` into rows of at most
/// `max_width` dots. Every character must fit `max_width` on its own.
///
/// A row may end after a space or after a full-width character. An ASCII
/// word that would cross the edge moves to the next row as a whole when the
/// current row has such a break opportunity; otherwise the row is cut before
/// the overflowing character. Spaces at row ends are dropped.
fn wrap(text: &str, max_width: u32, ascii_width: u32) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut width = 0;
    // Byte offset in `row` where the next row could start.
    let mut break_at: Option<usize> = None;
    for c in text.chars() {
        let char_width = char_width(c, ascii_width);
        if width + char_width > max_width {
            match break_at {
                Some(at) if c != ' ' && c.is_ascii() => {
                    // The tail after a break opportunity is a single ASCII
                    // word, which fits next to `c` because the head it
                    // leaves behind is at least as wide as `c`.
                    let word = row.split_off(at);
                    push_row(&mut rows, row);
                    width = word.len() as u32 * ascii_width;
                    row = word;
                }
                _ => {
                    push_row(&mut rows, std::mem::take(&mut row));
                    width = 0;
                }
            }
            break_at = None;
        }
        if c == ' ' && row.is_empty() {
            continue;
        }
        row.push(c);
        width += char_width;
        if c == ' ' || !c.is_ascii() {
            break_at = Some(row.len());
        }
    }
    push_row(&mut rows, row);
    rows
}

fn push_row(rows: &mut Vec<String>, mut row: String) {
    row.truncate(row.trim_end().len());
    if !row.is_empty() {
        rows.push(row);
    }
}

/// Replaces control characters (C0, DEL, C1) with spaces and trims
/// surrounding whitespace.
fn sanitize(text: &str) -> String {
    let mut clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    clean.truncate(clean.trim_end().len());
    let leading = clean.len() - clean.trim_start().len();
    clean.drain(..leading);
    clean
}

fn invalid_label(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::InvalidLabel, message)
}

fn invalid_barcode(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::InvalidBarcode, message)
}

fn overflow(message: String) -> AgentError {
    AgentError::new(ErrorCode::LabelOverflow, message)
}

#[cfg(test)]
mod tests {
    use super::{Tenths, wrap};

    #[test]
    fn wrap_mixes_full_width_and_ascii() {
        assert_eq!(wrap("中文abc def", 6, 1), ["中文", "abc", "def"]);
        assert_eq!(wrap("ab  cd   ", 3, 1), ["ab", "cd"]);
        assert_eq!(wrap("abc中", 4, 1), ["abc", "中"]);
    }

    #[test]
    fn tenths_round_and_ceil() {
        assert_eq!(Tenths::round(76.24).to_string(), "76.2");
        assert_eq!(Tenths::round(80.0).to_string(), "80");
        // 400 dots at 203 dpi are 50.049 mm: rounding up keeps every row.
        assert_eq!(Tenths::ceil(400.0 * 25.4 / 203.0).to_string(), "50.1");
        assert_eq!(Tenths::ceil(203.0 * 25.4 / 203.0).to_string(), "25.4");
    }
}

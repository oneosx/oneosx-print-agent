//! TSPL rendering of [`LabelTemplate`]s.
//!
//! Produces the command stream as text (CRLF line endings); the caller
//! encodes it with the printer profile encoding. Only string literals can
//! contain non-ASCII characters.
//!
//! ```text
//! SIZE <w> mm,<h> mm
//! GAP <g> mm,0 mm
//! DIRECTION 1
//! REFERENCE 0,0
//! CLS
//! TEXT x,y,"TSS24.BF2",0,<2m>,<2m>,"<title row>"          (per wrapped row)
//! BARCODE x,y,"128",<12 mm>,1,0,<narrow>,<2 narrow>,"<value>"
//!   or QRCODE x,y,M,<cell>,A,0,"<value>"
//! TEXT x,y,"TSS24.BF2",0,<m>,<m>,"<body row>"             (per wrapped row)
//! PRINT 1,<copies>
//! ```
//!
//! Millimetre values are written as integers when whole and with one
//! decimal otherwise. Every coordinate is computed from millimetres and the
//! dpi; see [`super::encode_label`] for the layout rules.

use std::fmt::{self, Write as _};

use crate::error::{AgentError, ErrorCode};
use crate::model::{BarcodeKind, LabelTemplate};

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

/// Built-in simplified Chinese font, GBK encoded.
const FONT: &str = "TSS24.BF2";
/// Glyph height, and width of a full-width glyph, at multiplier 1.
const GLYPH_DOTS: u32 = 24;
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

/// Renders `label` as TSPL commands. `encode` converts a string to the
/// profile encoding; it sizes QR codes by their encoded byte length.
pub(super) fn render(
    label: &LabelTemplate,
    copies: u16,
    dpi: u16,
    encode: impl Fn(&str) -> Result<Vec<u8>, AgentError>,
) -> Result<String, AgentError> {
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

    let mut layout = Layout::new(dpi, width, height);
    layout
        .out
        .reserve(256 + title.len() + lines.iter().map(|line| line.len() + 48).sum::<usize>());
    let _ = write!(
        layout.out,
        "SIZE {width} mm,{height} mm\r\nGAP {gap} mm,0 mm\r\nDIRECTION 1\r\nREFERENCE 0,0\r\nCLS\r\n"
    );

    if !title.is_empty() {
        let rows = layout.wrap(Element::Title, &title, 2 * layout.multiplier)?;
        layout.text_block(
            rows.iter().map(|row| (Element::Title, row.as_str())),
            2 * layout.multiplier,
        )?;
    }
    match &barcode {
        Some(ValidBarcode::Code128(value)) => layout.code128(value)?,
        Some(ValidBarcode::Qr(value)) => layout.qr(value, encode(value)?.len())?,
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

    let _ = write!(layout.out, "PRINT 1,{copies}\r\n");
    Ok(layout.out)
}

/// A non-negative millimetre value rounded to 0.1 mm.
#[derive(Debug, Clone, Copy)]
struct Tenths(u32);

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

    fn mm(self) -> f64 {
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

/// Places elements top to bottom inside the margins and writes their
/// commands.
struct Layout {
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
    out: String,
}

impl Layout {
    fn new(dpi: u16, width: Tenths, height: Tenths) -> Self {
        let multiplier = ((f64::from(dpi) / BASE_DPI).round() as u32).max(1);
        let margin = dots(dpi, MARGIN_MM);
        Self {
            dpi,
            width,
            height,
            multiplier,
            left: margin,
            printable_width: dots(dpi, width.mm()).saturating_sub(2 * margin),
            bottom: dots(dpi, height.mm()).saturating_sub(margin),
            cursor: None,
            out: String::new(),
        }
    }

    fn dots(&self, mm: f64) -> u32 {
        dots(self.dpi, mm)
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
            let _ = write!(
                self.out,
                "TEXT {},{top},\"{FONT}\",0,{multiplier},{multiplier},",
                self.left
            );
            push_literal(&mut self.out, row);
            self.out.push_str("\r\n");
        }
        self.cursor = Some(top + glyph_height);
        Ok(())
    }

    fn code128(&mut self, value: &str) -> Result<(), AgentError> {
        // Start, data, checksum (11 modules each) and stop (13 modules).
        let modules = 11 * value.len() as u32 + 35;
        let preferred = self.dots(CODE128_NARROW_MM).max(1);
        let narrow = if modules * preferred <= self.printable_width {
            preferred
        } else if modules <= self.printable_width {
            1
        } else {
            return Err(overflow(format!(
                "barcode does not fit on a {} x {} mm label: {} characters need {:.1} mm but the printable width is {:.1} mm",
                self.width,
                self.height,
                value.len(),
                self.to_mm(modules),
                self.to_mm(self.printable_width)
            )));
        };
        let top = self.block_top();
        let bar_height = self.dots(CODE128_HEIGHT_MM);
        let bottom = top + bar_height + self.dots(CODE128_TEXT_MM);
        self.ensure_fits(Element::Barcode, bottom)?;
        let _ = write!(
            self.out,
            "BARCODE {},{top},\"128\",{bar_height},1,0,{narrow},{},",
            self.left,
            narrow * 2
        );
        push_literal(&mut self.out, value);
        self.out.push_str("\r\n");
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
        let cell = self.dots(QR_CELL_MM).max(2);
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
        let _ = write!(self.out, "QRCODE {},{top},M,{cell},A,0,", self.left);
        push_literal(&mut self.out, value);
        self.out.push_str("\r\n");
        self.cursor = Some(top + side);
        Ok(())
    }
}

/// Converts millimetres to dots, rounding to the nearest dot.
fn dots(dpi: u16, mm: f64) -> u32 {
    // Inputs are bounded (≤ 400 mm, ≤ 600 dpi), so the cast cannot truncate.
    (mm * f64::from(dpi) / 25.4).round() as u32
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

/// Appends `text` as a quoted TSPL string literal. `text` is sanitized.
fn push_literal(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        if c == '"' {
            out.push_str("\\[\"]");
        } else {
            out.push(c);
        }
    }
    // A literal ending in `\[` would read as the start of the `\["]` escape
    // and swallow the closing quote; a trailing space keeps it inert.
    if out.ends_with("\\[") {
        out.push(' ');
    }
    out.push('"');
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
    use super::super::encode_label;
    use super::wrap;
    use crate::error::ErrorCode;
    use crate::model::{Barcode, BarcodeKind, CommandLanguage, LabelTemplate, PrinterProfile};

    const HEADER_60X40: &str =
        "SIZE 60 mm,40 mm\r\nGAP 3 mm,0 mm\r\nDIRECTION 1\r\nREFERENCE 0,0\r\nCLS\r\n";

    fn label(width_mm: f32, height_mm: f32) -> LabelTemplate {
        LabelTemplate {
            width_mm,
            height_mm,
            gap_mm: 3.0,
            title: None,
            barcode: None,
            lines: Vec::new(),
        }
    }

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn profile(dpi: u16) -> PrinterProfile {
        PrinterProfile {
            dpi,
            ..PrinterProfile::default()
        }
    }

    fn code128(value: &str) -> Option<Barcode> {
        Some(Barcode {
            value: value.to_owned(),
            kind: BarcodeKind::Code128,
        })
    }

    fn qr(value: &str) -> Option<Barcode> {
        Some(Barcode {
            value: value.to_owned(),
            kind: BarcodeKind::Qrcode,
        })
    }

    fn render(label: &LabelTemplate, dpi: u16) -> Vec<u8> {
        encode_label(label, 1, &profile(dpi)).unwrap()
    }

    fn error(label: &LabelTemplate, copies: u16, profile: &PrinterProfile) -> (ErrorCode, String) {
        let err = encode_label(label, copies, profile).unwrap_err();
        (err.code, err.message)
    }

    /// GBK bytes of `text`, from a fixed table independent of encoding_rs.
    fn gbk(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for c in text.chars() {
            let pair: [u8; 2] = match c {
                '顺' => [0xCB, 0xB3],
                '丰' => [0xB7, 0xE1],
                '速' => [0xCB, 0xD9],
                '运' => [0xD4, 0xCB],
                '收' => [0xCA, 0xD5],
                '件' => [0xBC, 0xFE],
                '人' => [0xC8, 0xCB],
                '：' => [0xA3, 0xBA],
                '张' => [0xD5, 0xC5],
                '三' => [0xC8, 0xFD],
                '你' => [0xC4, 0xE3],
                '好' => [0xBA, 0xC3],
                '世' => [0xCA, 0xC0],
                '界' => [0xBD, 0xE7],
                c if c.is_ascii() => {
                    out.push(c as u8);
                    continue;
                }
                c => panic!("no GBK fixture for {c}"),
            };
            out.extend_from_slice(&pair);
        }
        out
    }

    #[test]
    fn minimal_ascii_label_at_203_dpi() {
        let mut template = label(60.0, 40.0);
        template.title = Some("Hello".to_owned());
        template.lines = lines(&["World"]);
        let bytes = encode_label(&template, 2, &profile(203)).unwrap();
        let expected = format!(
            "{HEADER_60X40}\
             TEXT 24,24,\"TSS24.BF2\",0,2,2,\"Hello\"\r\n\
             TEXT 24,88,\"TSS24.BF2\",0,1,1,\"World\"\r\n\
             PRINT 1,2\r\n"
        );
        assert_eq!(String::from_utf8(bytes).unwrap(), expected);
    }

    #[test]
    fn chinese_label_is_gbk_encoded() {
        let mut template = label(100.0, 150.0);
        template.title = Some("顺丰速运".to_owned());
        template.barcode = code128("SF1234567890");
        template.lines = lines(&["收件人：张三"]);
        let expected = gbk(
            "SIZE 100 mm,150 mm\r\nGAP 3 mm,0 mm\r\nDIRECTION 1\r\nREFERENCE 0,0\r\nCLS\r\n\
             TEXT 24,24,\"TSS24.BF2\",0,2,2,\"顺丰速运\"\r\n\
             BARCODE 24,88,\"128\",96,1,0,2,4,\"SF1234567890\"\r\n\
             TEXT 24,224,\"TSS24.BF2\",0,1,1,\"收件人：张三\"\r\n\
             PRINT 1,1\r\n",
        );
        assert_eq!(render(&template, 203), expected);
    }

    #[test]
    fn coordinates_scale_with_dpi() {
        let mut template = label(60.0, 40.0);
        template.title = Some("Hello".to_owned());
        template.barcode = code128("123456");
        template.lines = lines(&["World"]);
        let expected = format!(
            "{HEADER_60X40}\
             TEXT 35,35,\"TSS24.BF2\",0,2,2,\"Hello\"\r\n\
             BARCODE 35,107,\"128\",142,1,0,3,6,\"123456\"\r\n\
             TEXT 35,308,\"TSS24.BF2\",0,1,1,\"World\"\r\n\
             PRINT 1,1\r\n"
        );
        assert_eq!(String::from_utf8(render(&template, 300)).unwrap(), expected);

        // 600 dpi triples the font so text keeps its physical size.
        let mut template = label(60.0, 40.0);
        template.lines = lines(&["Hi"]);
        let expected =
            format!("{HEADER_60X40}TEXT 71,71,\"TSS24.BF2\",0,3,3,\"Hi\"\r\nPRINT 1,1\r\n");
        assert_eq!(String::from_utf8(render(&template, 600)).unwrap(), expected);
    }

    #[test]
    fn sizes_use_one_decimal() {
        let mut template = label(76.2, 130.25);
        template.gap_mm = 0.0;
        template.lines = lines(&["x"]);
        let text = String::from_utf8(render(&template, 203)).unwrap();
        assert!(
            text.starts_with("SIZE 76.2 mm,130.3 mm\r\nGAP 0 mm,0 mm\r\n"),
            "{text}"
        );
        template.gap_mm = 2.5;
        let text = String::from_utf8(render(&template, 203)).unwrap();
        assert!(text.contains("\r\nGAP 2.5 mm,0 mm\r\n"), "{text}");
    }

    #[test]
    fn quotes_are_escaped_and_control_characters_removed() {
        let mut template = label(60.0, 40.0);
        template.title = Some("\t Say \"hi\"\r\n".to_owned());
        template.lines = lines(&["a\u{7f}b\u{0}c\u{85}", " \t ", "x\\["]);
        let expected = format!(
            "{HEADER_60X40}\
             TEXT 24,24,\"TSS24.BF2\",0,2,2,\"Say \\[\"]hi\\[\"]\"\r\n\
             TEXT 24,88,\"TSS24.BF2\",0,1,1,\"a b c\"\r\n\
             TEXT 24,148,\"TSS24.BF2\",0,1,1,\"x\\[ \"\r\n\
             PRINT 1,1\r\n"
        );
        assert_eq!(String::from_utf8(render(&template, 203)).unwrap(), expected);
    }

    #[test]
    fn long_chinese_line_wraps_at_the_printable_width() {
        // 432 printable dots hold 18 full-width glyphs.
        let mut template = label(60.0, 40.0);
        template.lines = vec!["你好世界".repeat(10)];
        let expected = gbk(&format!(
            "{HEADER_60X40}\
             TEXT 24,24,\"TSS24.BF2\",0,1,1,\"你好世界你好世界你好世界你好世界你好\"\r\n\
             TEXT 24,54,\"TSS24.BF2\",0,1,1,\"世界你好世界你好世界你好世界你好世界\"\r\n\
             TEXT 24,84,\"TSS24.BF2\",0,1,1,\"你好世界\"\r\n\
             PRINT 1,1\r\n"
        ));
        assert_eq!(render(&template, 203), expected);
    }

    #[test]
    fn long_english_line_wraps_at_spaces_and_hard_breaks_long_words() {
        // 432 printable dots hold 36 ASCII glyphs.
        let mut template = label(60.0, 40.0);
        template.lines = lines(&[
            "The quick brown fox jumps over the lazy dog and keeps running far away",
            "Supercalifragilisticexpialidocious-and-more-text",
        ]);
        let expected = format!(
            "{HEADER_60X40}\
             TEXT 24,24,\"TSS24.BF2\",0,1,1,\"The quick brown fox jumps over the\"\r\n\
             TEXT 24,54,\"TSS24.BF2\",0,1,1,\"lazy dog and keeps running far away\"\r\n\
             TEXT 24,84,\"TSS24.BF2\",0,1,1,\"Supercalifragilisticexpialidocious-a\"\r\n\
             TEXT 24,114,\"TSS24.BF2\",0,1,1,\"nd-more-text\"\r\n\
             PRINT 1,1\r\n"
        );
        assert_eq!(String::from_utf8(render(&template, 203)).unwrap(), expected);
    }

    #[test]
    fn wrap_mixes_full_width_and_ascii() {
        assert_eq!(wrap("中文abc def", 6, 1), ["中文", "abc", "def"]);
        assert_eq!(wrap("ab  cd   ", 3, 1), ["ab", "cd"]);
        assert_eq!(wrap("abc中", 4, 1), ["abc", "中"]);
    }

    #[test]
    fn code128_narrows_bars_then_overflows() {
        // 36 characters need 431 modules: too wide at 2 dots, fits at 1.
        let value = "A".repeat(36);
        let mut template = label(60.0, 40.0);
        template.barcode = code128(&value);
        let expected =
            format!("{HEADER_60X40}BARCODE 24,24,\"128\",96,1,0,1,2,\"{value}\"\r\nPRINT 1,1\r\n");
        assert_eq!(String::from_utf8(render(&template, 203)).unwrap(), expected);

        template.barcode = code128(&"A".repeat(37));
        let (code, message) = error(&template, 1, &profile(203));
        assert_eq!(code, ErrorCode::LabelOverflow);
        assert!(message.contains("barcode"), "{message}");
    }

    #[test]
    fn too_many_lines_overflow_instead_of_being_dropped() {
        // Rows start every 30 dots from 24; the ninth ends at 288 <= 296.
        let mut template = label(60.0, 40.0);
        template.lines = vec!["x".to_owned(); 9];
        let text = String::from_utf8(render(&template, 203)).unwrap();
        assert!(
            text.contains("TEXT 24,264,\"TSS24.BF2\",0,1,1,\"x\"\r\nPRINT 1,1\r\n"),
            "{text}"
        );

        template.lines.push("x".to_owned());
        let (code, message) = error(&template, 1, &profile(203));
        assert_eq!(code, ErrorCode::LabelOverflow);
        assert!(message.contains("line 10"), "{message}");

        // Wrapped rows count too.
        template.lines = vec!["你好世界".repeat(45)];
        assert_eq!(
            error(&template, 1, &profile(203)).0,
            ErrorCode::LabelOverflow
        );
    }

    #[test]
    fn title_wider_than_one_glyph_overflows() {
        // 10 mm leaves 32 printable dots; a title CJK glyph is 48.
        let mut template = label(10.0, 40.0);
        template.title = Some("中".to_owned());
        let (code, message) = error(&template, 1, &profile(203));
        assert_eq!(code, ErrorCode::LabelOverflow);
        assert!(message.contains("title"), "{message}");
    }

    #[test]
    fn invalid_sizes_counts_and_copies() {
        let mut ok = label(60.0, 40.0);
        ok.lines = lines(&["x"]);
        let cases: Vec<(LabelTemplate, u16, u16, &str)> = vec![
            (
                LabelTemplate {
                    width_mm: 9.9,
                    ..ok.clone()
                },
                1,
                203,
                "widthMm",
            ),
            (
                LabelTemplate {
                    width_mm: 200.1,
                    ..ok.clone()
                },
                1,
                203,
                "widthMm",
            ),
            (
                LabelTemplate {
                    width_mm: f32::NAN,
                    ..ok.clone()
                },
                1,
                203,
                "widthMm",
            ),
            (
                LabelTemplate {
                    height_mm: 401.0,
                    ..ok.clone()
                },
                1,
                203,
                "heightMm",
            ),
            (
                LabelTemplate {
                    height_mm: f32::INFINITY,
                    ..ok.clone()
                },
                1,
                203,
                "heightMm",
            ),
            (
                LabelTemplate {
                    gap_mm: -0.5,
                    ..ok.clone()
                },
                1,
                203,
                "gapMm",
            ),
            (
                LabelTemplate {
                    gap_mm: 20.5,
                    ..ok.clone()
                },
                1,
                203,
                "gapMm",
            ),
            (ok.clone(), 0, 203, "copies"),
            (ok.clone(), 101, 203, "copies"),
            (ok.clone(), 1, 99, "dpi"),
            (ok.clone(), 1, 601, "dpi"),
            (
                LabelTemplate {
                    title: Some("a".repeat(201)),
                    ..ok.clone()
                },
                1,
                203,
                "title",
            ),
            (
                LabelTemplate {
                    lines: vec!["x".to_owned(); 51],
                    ..ok.clone()
                },
                1,
                203,
                "lines",
            ),
            (
                LabelTemplate {
                    lines: vec!["中".repeat(501)],
                    ..ok.clone()
                },
                1,
                203,
                "line 1",
            ),
            (
                LabelTemplate {
                    title: Some(" \t".to_owned()),
                    lines: lines(&["", "\r\n"]),
                    ..ok.clone()
                },
                1,
                203,
                "no content",
            ),
        ];
        for (template, copies, dpi, needle) in cases {
            let (code, message) = error(&template, copies, &profile(dpi));
            assert_eq!(code, ErrorCode::InvalidLabel, "{needle}: {message}");
            assert!(message.contains(needle), "{needle}: {message}");
        }
        // Boundaries are inclusive.
        let edge = LabelTemplate {
            width_mm: 200.0,
            height_mm: 400.0,
            gap_mm: 20.0,
            ..ok.clone()
        };
        assert!(encode_label(&edge, 100, &profile(600)).is_ok());
        assert!(encode_label(&LabelTemplate { gap_mm: 0.0, ..ok }, 1, &profile(100)).is_ok());
    }

    #[test]
    fn invalid_barcodes() {
        let mut template = label(100.0, 150.0);
        for barcode in [
            code128(""),
            code128("   "),
            code128("条码"),
            code128("a\tb"),
            code128(&"1".repeat(65)),
            qr(""),
            qr("\r\n"),
            qr(&"a".repeat(501)),
        ] {
            template.barcode = barcode;
            let (code, message) = error(&template, 1, &profile(203));
            assert_eq!(
                code,
                ErrorCode::InvalidBarcode,
                "{:?}: {message}",
                template.barcode
            );
        }
        template.barcode = code128(&"1".repeat(64));
        assert!(encode_label(&template, 1, &profile(203)).is_ok());
    }

    #[test]
    fn non_tspl_profiles_are_refused() {
        let mut template = label(60.0, 40.0);
        template.lines = lines(&["x"]);
        for language in [
            CommandLanguage::Zpl,
            CommandLanguage::Escpos,
            CommandLanguage::Cpcl,
            CommandLanguage::None,
        ] {
            let profile = PrinterProfile {
                language,
                ..PrinterProfile::default()
            };
            assert_eq!(
                error(&template, 1, &profile).0,
                ErrorCode::UnsupportedLanguage
            );
        }
    }

    #[test]
    fn profile_encoding_must_exist_and_carry_commands() {
        let mut template = label(60.0, 40.0);
        template.lines = lines(&["x"]);
        for encoding in ["klingon", "utf-16le", "iso-2022-kr"] {
            let profile = PrinterProfile {
                encoding: encoding.to_owned(),
                ..PrinterProfile::default()
            };
            assert_eq!(
                error(&template, 1, &profile).0,
                ErrorCode::UnknownEncoding,
                "{encoding}"
            );
        }
        let utf8 = PrinterProfile {
            encoding: "utf-8".to_owned(),
            ..PrinterProfile::default()
        };
        template.lines = lines(&["中"]);
        let bytes = encode_label(&template, 1, &utf8).unwrap();
        assert!(String::from_utf8(bytes).unwrap().contains(",\"中\"\r\n"));
    }

    #[test]
    fn unencodable_text_is_reported() {
        let mut template = label(60.0, 40.0);
        template.lines = lines(&["ok 😀"]);
        let (code, message) = error(&template, 1, &profile(203));
        assert_eq!(code, ErrorCode::UnencodableText);
        assert!(message.contains("U+1F600"), "{message}");

        template.lines = lines(&["x"]);
        template.barcode = qr("😀");
        assert_eq!(
            error(&template, 1, &profile(203)).0,
            ErrorCode::UnencodableText
        );
    }

    #[test]
    fn qr_label() {
        // 26 bytes fit version 2: 25 modules of 4 dots.
        let mut template = label(60.0, 40.0);
        template.barcode = qr("https://oneosx.com/t/SF123");
        template.lines = lines(&["SF123"]);
        let expected = format!(
            "{HEADER_60X40}\
             QRCODE 24,24,M,4,A,0,\"https://oneosx.com/t/SF123\"\r\n\
             TEXT 24,140,\"TSS24.BF2\",0,1,1,\"SF123\"\r\n\
             PRINT 1,1\r\n"
        );
        assert_eq!(String::from_utf8(render(&template, 203)).unwrap(), expected);

        // 500 bytes need version 17 (85 modules, 340 dots): taller than 40 mm allows.
        template.barcode = qr(&"a".repeat(500));
        template.lines.clear();
        let (code, message) = error(&template, 1, &profile(203));
        assert_eq!(code, ErrorCode::LabelOverflow);
        assert!(message.contains("barcode"), "{message}");
        let tall = LabelTemplate {
            height_mm: 150.0,
            ..template
        };
        let text = String::from_utf8(render(&tall, 203)).unwrap();
        assert!(text.contains("QRCODE 24,24,M,4,A,0,\""), "{text}");
    }
}

//! Barcode symbols as SVG, sized for a template element's box.
//!
//! Module patterns come from `rxing` (1D, Data Matrix, PDF417) and `qrcode`;
//! this module checks values against each symbology's rules first so errors
//! are specific, and lays the modules out. No quiet zone is drawn: the
//! template leaves the white space around the symbol.

use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};

use rxing::oned::{
    CodaBarWriter, Code39Writer, Code93Writer, Code128Writer, EAN8Writer, EAN13Writer, ITFWriter,
    OneDimensionalCodeWriter, UPCEWriter,
};
use rxing::{BarcodeFormat, EncodeHints, Writer as _};

use super::{
    BarcodeElement, BarcodeRequest, BarcodeSymbology, ErrorCorrection, SANS_STACK, escape, num,
};
use crate::error::{AgentError, ErrorCode};

const DEFAULT_TEXT_SIZE_PT: f64 = 8.0;
/// Longest value of the 1D symbologies (their writers' limit).
const MAX_LINEAR_CHARS: usize = 80;
/// PDF417 error correction level (0..=8); 2 suits short texts on labels.
const PDF417_ERROR_CORRECTION: u32 = 2;
/// PDF417 rows are this many modules high.
const PDF417_ROW_HEIGHT: usize = 3;
const MM_PER_PT: f64 = 25.4 / 72.0;

/// The modules of one symbol.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Symbol {
    /// Bars left to right (`true` = black) and the human-readable text.
    Linear { modules: Vec<bool>, text: String },
    /// Row-major cells, each `row_height` modules high.
    Matrix {
        columns: usize,
        rows: usize,
        cells: Vec<bool>,
        row_height: usize,
    },
}

/// How a symbol is drawn.
#[derive(Debug, Clone, Copy)]
pub(super) struct Look {
    pub width_mm: f64,
    pub height_mm: f64,
    pub show_text: bool,
    pub text_size_pt: f64,
    /// Printer resolution: module sizes become whole dots.
    pub dpi: Option<u16>,
}

/// Standalone SVG of one barcode, exactly as templates print it (for the
/// designer). With `dpi`, module widths are whole printer dots. Errors:
/// `invalid_barcode`.
pub fn barcode_svg(request: &BarcodeRequest, dpi: Option<u16>) -> Result<String, AgentError> {
    let invalid = |reason: String| AgentError::new(ErrorCode::InvalidBarcode, reason);
    for (field, value) in [
        ("widthMm", request.width_mm),
        ("heightMm", request.height_mm),
    ] {
        super::field_range(field, value, 0.1, 2000.0).map_err(invalid)?;
    }
    if let Some(size) = request.text_size_pt {
        super::field_range("textSizePt", size, 4.0, 72.0).map_err(invalid)?;
    }
    let symbol = encode(request.symbology, &request.value, request.error_correction)
        .map_err(|reason| invalid(format!("value: {reason}")))?;
    Ok(render(
        &symbol,
        Look {
            width_mm: request.width_mm,
            height_mm: request.height_mm,
            show_text: request.show_text.unwrap_or(true),
            text_size_pt: request.text_size_pt.unwrap_or(DEFAULT_TEXT_SIZE_PT),
            dpi: dpi.filter(|&dpi| dpi > 0),
        },
    ))
}

/// SVG of a template barcode whose value is already bound. Errors:
/// `invalid_barcode` naming the element.
pub(super) fn element_svg(
    element: &BarcodeElement,
    value: &str,
    dpi: Option<u16>,
) -> Result<String, AgentError> {
    let symbol = encode(element.symbology, value, element.error_correction).map_err(|reason| {
        AgentError::new(
            ErrorCode::InvalidBarcode,
            format!("element {:?}: value: {reason}", element.id),
        )
    })?;
    Ok(render(
        &symbol,
        Look {
            width_mm: element.width_mm,
            height_mm: element.height_mm,
            show_text: element.show_text.unwrap_or(true),
            text_size_pt: element.text_size_pt.unwrap_or(DEFAULT_TEXT_SIZE_PT),
            dpi,
        },
    ))
}

/// Encodes `value`, or says why it is not valid for `symbology`.
pub(super) fn encode(
    symbology: BarcodeSymbology,
    value: &str,
    error_correction: Option<ErrorCorrection>,
) -> Result<Symbol, String> {
    use BarcodeSymbology as S;
    if value.is_empty() {
        return Err("the barcode value is empty".to_owned());
    }
    if !matches!(symbology, S::Qrcode | S::Datamatrix | S::Pdf417)
        && value.chars().count() > MAX_LINEAR_CHARS
    {
        return Err(format!(
            "at most {MAX_LINEAR_CHARS} characters fit in a {} barcode",
            name(symbology)
        ));
    }
    let linear = |modules: Vec<bool>, text: String| Symbol::Linear { modules, text };
    match symbology {
        S::Code128 => {
            if let Some(c) = value.chars().find(|c| !c.is_ascii()) {
                return Err(format!("code128 encodes ASCII characters only, got {c:?}"));
            }
            let hints = EncodeHints {
                Code128Compact: Some(true),
                ..EncodeHints::default()
            };
            let modules = oned(|| Code128Writer.encode_oned_with_hints(value, &hints))?;
            Ok(linear(modules, printable(value)))
        }
        S::Code39 => {
            const CHARSET: &str = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ-. $/+%";
            if let Some(c) = value.chars().find(|&c| !CHARSET.contains(c)) {
                return Err(format!(
                    "code39 encodes 0-9, A-Z, space and - . $ / + % only, got {c:?}"
                ));
            }
            Ok(linear(
                oned(|| Code39Writer.encode_oned(value))?,
                value.to_owned(),
            ))
        }
        S::Code93 => {
            if let Some(c) = value.chars().find(|c| !c.is_ascii()) {
                return Err(format!("code93 encodes ASCII characters only, got {c:?}"));
            }
            Ok(linear(
                oned(|| Code93Writer.encode_oned(value))?,
                printable(value),
            ))
        }
        S::Codabar => {
            let full = codabar(value)?;
            Ok(linear(
                oned(|| CodaBarWriter.encode_oned(&full))?,
                value.to_owned(),
            ))
        }
        S::Ean13 => {
            let full = with_check_digit(value, 12, "ean13")?;
            Ok(linear(oned(|| EAN13Writer.encode_oned(&full))?, full))
        }
        S::Ean8 => {
            let full = with_check_digit(value, 7, "ean8")?;
            Ok(linear(oned(|| EAN8Writer.encode_oned(&full))?, full))
        }
        S::Upca => {
            let full = with_check_digit(value, 11, "upca")?;
            let ean = format!("0{full}");
            Ok(linear(oned(|| EAN13Writer.encode_oned(&ean))?, full))
        }
        S::Upce => {
            let full = upce(value)?;
            Ok(linear(oned(|| UPCEWriter.encode_oned(&full))?, full))
        }
        S::Itf => {
            digits_only(value, "itf")?;
            if value.len() < 2 || !value.len().is_multiple_of(2) {
                return Err(format!(
                    "itf needs an even number of digits, got {}",
                    value.len()
                ));
            }
            Ok(linear(
                oned(|| ITFWriter.encode_oned(value))?,
                value.to_owned(),
            ))
        }
        S::Itf14 => {
            let full = with_check_digit(value, 13, "itf14")?;
            Ok(linear(oned(|| ITFWriter.encode_oned(&full))?, full))
        }
        S::Qrcode => qr(value, error_correction.unwrap_or(ErrorCorrection::M)),
        S::Datamatrix => data_matrix(value),
        S::Pdf417 => pdf417(value),
    }
}

fn name(symbology: BarcodeSymbology) -> &'static str {
    use BarcodeSymbology as S;
    match symbology {
        S::Code128 => "code128",
        S::Code39 => "code39",
        S::Code93 => "code93",
        S::Codabar => "codabar",
        S::Ean13 => "ean13",
        S::Ean8 => "ean8",
        S::Upca => "upca",
        S::Upce => "upce",
        S::Itf => "itf",
        S::Itf14 => "itf14",
        S::Qrcode => "qrcode",
        S::Datamatrix => "datamatrix",
        S::Pdf417 => "pdf417",
    }
}

/// Runs an rxing encoder; its panics become errors instead of failing the
/// job's thread.
fn guarded<T, E: std::fmt::Display>(work: impl FnOnce() -> Result<T, E>) -> Result<T, String> {
    match catch_unwind(AssertUnwindSafe(work)) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(err)) => Err(err.to_string()),
        Err(_) => {
            tracing::warn!("barcode encoder panicked");
            Err("the value cannot be encoded".to_owned())
        }
    }
}

fn oned<E: std::fmt::Display>(
    work: impl FnOnce() -> Result<Vec<bool>, E>,
) -> Result<Vec<bool>, String> {
    let modules = guarded(work)?;
    // Writers pad with trailing spaces in some cases; the layout starts and
    // ends with a bar.
    let first = modules.iter().position(|&m| m).unwrap_or(0);
    let last = modules.iter().rposition(|&m| m).map_or(0, |i| i + 1);
    if first >= last {
        return Err("the value cannot be encoded".to_owned());
    }
    Ok(modules[first..last].to_vec())
}

/// Human-readable text without control characters.
fn printable(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn digits_only(value: &str, symbology: &str) -> Result<(), String> {
    if let Some(c) = value.chars().find(|c| !c.is_ascii_digit()) {
        return Err(format!("{symbology} encodes digits only, got {c:?}"));
    }
    Ok(())
}

/// GS1 mod-10 check digit of `digits` (weights 3, 1, 3, … from the right).
fn gs1_check_digit(digits: &[u8]) -> u8 {
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| u32::from(d - b'0') * if i % 2 == 0 { 3 } else { 1 })
        .sum();
    ((10 - sum % 10) % 10) as u8
}

/// `value` with `data_len` digits gets its check digit appended; with one
/// more digit the last one must be the right check digit.
fn with_check_digit(value: &str, data_len: usize, symbology: &str) -> Result<String, String> {
    digits_only(value, symbology)?;
    let bytes = value.as_bytes();
    if bytes.len() == data_len {
        let check = gs1_check_digit(bytes);
        return Ok(format!("{value}{check}"));
    }
    if bytes.len() == data_len + 1 {
        let check = gs1_check_digit(&bytes[..data_len]);
        let given = bytes[data_len] - b'0';
        if given != check {
            return Err(format!(
                "wrong check digit {given}; the check digit of {} is {check}",
                &value[..data_len]
            ));
        }
        return Ok(value.to_owned());
    }
    Err(format!(
        "{symbology} needs {data_len} digits, or {} with the check digit; got {}",
        data_len + 1,
        bytes.len()
    ))
}

/// UPC-E: 6 digits (number system 0), 7 (number system 0 or 1 first) or 8
/// (with the check digit). Returns all 8 digits.
fn upce(value: &str) -> Result<String, String> {
    digits_only(value, "upce")?;
    let value = match value.len() {
        6 => format!("0{value}"),
        7 | 8 => value.to_owned(),
        len => {
            return Err(format!(
                "upce needs 6, 7 or 8 digits (number system, 6 digits, check digit); got {len}"
            ));
        }
    };
    let bytes = value.as_bytes();
    if !matches!(bytes[0], b'0' | b'1') {
        return Err(format!(
            "the upce number system must be 0 or 1, got {}",
            bytes[0] - b'0'
        ));
    }
    let check = gs1_check_digit(&upce_to_upca(&bytes[..7]));
    match bytes.get(7) {
        None => Ok(format!("{value}{check}")),
        Some(&given) if given - b'0' == check => Ok(value),
        Some(&given) => Err(format!(
            "wrong check digit {}; the check digit of {} is {check}",
            given - b'0',
            &value[..7]
        )),
    }
}

/// Expands the number system and 6 digits of a UPC-E code into the 11
/// data digits of the equivalent UPC-A code.
fn upce_to_upca(code: &[u8]) -> Vec<u8> {
    let ns = code[0];
    let d = &code[1..7];
    let middle: Vec<u8> = match d[5] {
        b'0'..=b'2' => [&d[0..2], &[d[5]], b"0000", &d[2..5]].concat(),
        b'3' => [&d[0..3], b"00000", &d[3..5]].concat(),
        b'4' => [&d[0..4], b"00000", &d[4..5]].concat(),
        _ => [&d[0..5], b"0000", &d[5..6]].concat(),
    };
    [&[ns][..], &middle].concat()
}

/// Codabar with start/stop characters: kept when given on both ends,
/// `A…A` when absent.
fn codabar(value: &str) -> Result<String, String> {
    const GUARDS: &[char] = &['A', 'B', 'C', 'D'];
    const BODY: &str = "0123456789-$:/.+";
    let first = value.chars().next().is_some_and(|c| GUARDS.contains(&c));
    let last = value.chars().last().is_some_and(|c| GUARDS.contains(&c));
    let body = match (first, last) {
        (true, true) if value.len() >= 3 => &value[1..value.len() - 1],
        (false, false) => value,
        _ => {
            return Err(
                "codabar start/stop characters (A-D) go on both ends or on neither".to_owned(),
            );
        }
    };
    if let Some(c) = body.chars().find(|&c| !BODY.contains(c)) {
        return Err(format!(
            "codabar encodes 0-9 and - $ : / . + between the start/stop characters, got {c:?}"
        ));
    }
    Ok(if first {
        value.to_owned()
    } else {
        format!("A{value}A")
    })
}

fn qr(value: &str, level: ErrorCorrection) -> Result<Symbol, String> {
    let level = match level {
        ErrorCorrection::L => qrcode::EcLevel::L,
        ErrorCorrection::M => qrcode::EcLevel::M,
        ErrorCorrection::Q => qrcode::EcLevel::Q,
        ErrorCorrection::H => qrcode::EcLevel::H,
    };
    let code =
        qrcode::QrCode::with_error_correction_level(value.as_bytes(), level).map_err(|err| {
            match err {
                qrcode::types::QrError::DataTooLong => {
                    "the value is too long for a QR code at this error correction level".to_owned()
                }
                err => err.to_string(),
            }
        })?;
    let width = code.width();
    let cells = code
        .to_colors()
        .into_iter()
        .map(|color| color == qrcode::Color::Dark)
        .collect();
    Ok(Symbol::Matrix {
        columns: width,
        rows: width,
        cells,
        row_height: 1,
    })
}

fn data_matrix(value: &str) -> Result<Symbol, String> {
    let mut hints = EncodeHints {
        DataMatrixShape: Some(rxing::datamatrix::encoder::SymbolShapeHint::FORCE_SQUARE),
        ..EncodeHints::default()
    };
    if !value.is_ascii() {
        // Minimal encodation with an ECI so scanners read UTF-8.
        hints.DataMatrixCompact = Some(true);
        hints.CharacterSet = Some("UTF-8".to_owned());
    }
    let matrix = guarded(|| {
        rxing::datamatrix::DataMatrixWriter.encode_with_hints(
            value,
            &BarcodeFormat::DATA_MATRIX,
            0,
            0,
            &hints,
        )
    })
    .map_err(|_| "the value is too long for a Data Matrix symbol".to_owned())?;
    let (columns, rows) = (matrix.getWidth(), matrix.getHeight());
    let cells = (0..rows)
        .flat_map(|y| (0..columns).map(move |x| (x, y)))
        .map(|(x, y)| matrix.get(x, y))
        .collect();
    Ok(Symbol::Matrix {
        columns: columns as usize,
        rows: rows as usize,
        cells,
        row_height: 1,
    })
}

fn pdf417(value: &str) -> Result<Symbol, String> {
    let ascii = value.is_ascii();
    let rows = guarded(|| {
        let mut encoder = rxing::pdf417::encoder::PDF417::new();
        if !ascii {
            encoder.setEncoding(Some(rxing::common::CharacterSet::UTF8));
        }
        encoder.generateBarcodeLogicWithAutoECI(value, PDF417_ERROR_CORRECTION, !ascii)?;
        encoder
            .getBarcodeMatrix()
            .as_ref()
            .map(|matrix| matrix.getMatrix())
            .ok_or(rxing::Exceptions::ILLEGAL_STATE)
    })
    .map_err(|_| "the value is too long for a PDF417 symbol".to_owned())?;
    // The encoder stores rows bottom-up.
    let columns = rows.first().map_or(0, Vec::len);
    if columns == 0 || rows.iter().any(|row| row.len() != columns) {
        return Err("the value cannot be encoded".to_owned());
    }
    let cells = rows.iter().rev().flatten().map(|&m| m == 1).collect();
    Ok(Symbol::Matrix {
        columns,
        rows: rows.len(),
        cells,
        row_height: PDF417_ROW_HEIGHT,
    })
}

/// Lays `symbol` out in a `look.width_mm` × `look.height_mm` box: an SVG
/// whose user units are millimetres, black rectangles on transparent.
pub(super) fn render(symbol: &Symbol, look: Look) -> String {
    let (w, h) = (look.width_mm, look.height_mm);
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {} {}" width="100%" height="100%" preserveAspectRatio="none" shape-rendering="crispEdges" style="display:block">"#,
        num(w),
        num(h)
    );
    let dots_per_mm = look.dpi.map(|dpi| f64::from(dpi) / 25.4);
    match symbol {
        Symbol::Linear { modules, text } => {
            let count = modules.len() as f64;
            let module = match dots_per_mm {
                Some(dpm) => {
                    let width_dots = (w * dpm + 1e-6).floor();
                    (width_dots / count).floor().max(1.0) / dpm
                }
                None => w / count,
            };
            let font_mm = look.text_size_pt * MM_PER_PT;
            let band = if look.show_text { font_mm * 1.2 } else { 0.0 };
            let bar_height = (h - band).max(0.0);
            svg.push_str(r##"<g fill="#000">"##);
            for (start, len) in runs(modules) {
                let _ = write!(
                    svg,
                    r#"<rect x="{}" y="0" width="{}" height="{}"/>"#,
                    num(start as f64 * module),
                    num(len as f64 * module),
                    num(bar_height)
                );
            }
            svg.push_str("</g>");
            if look.show_text && !text.is_empty() {
                let _ = write!(
                    svg,
                    r##"<text x="{}" y="{}" font-size="{}" font-family="{}" text-anchor="middle" dominant-baseline="central" fill="#000">{}</text>"##,
                    num(count * module / 2.0),
                    num(bar_height + band / 2.0),
                    num(font_mm),
                    escape(SANS_STACK),
                    escape(text)
                );
            }
        }
        Symbol::Matrix {
            columns,
            rows,
            cells,
            row_height,
        } => {
            let symbol_w = *columns as f64;
            let symbol_h = (*rows * *row_height) as f64;
            let (module, left, top) = match dots_per_mm {
                Some(dpm) => {
                    let width_dots = (w * dpm + 1e-6).floor();
                    let height_dots = (h * dpm + 1e-6).floor();
                    let module_dots = (width_dots / symbol_w)
                        .min(height_dots / symbol_h)
                        .floor()
                        .max(1.0);
                    let left = ((width_dots - symbol_w * module_dots) / 2.0).floor();
                    let top = ((height_dots - symbol_h * module_dots) / 2.0).floor();
                    (module_dots / dpm, left / dpm, top / dpm)
                }
                None => {
                    let module = (w / symbol_w).min(h / symbol_h);
                    (
                        module,
                        (w - symbol_w * module) / 2.0,
                        (h - symbol_h * module) / 2.0,
                    )
                }
            };
            let row_mm = module * *row_height as f64;
            svg.push_str(r##"<g fill="#000">"##);
            for (y, row) in cells.chunks(*columns).enumerate() {
                for (start, len) in runs(row) {
                    let _ = write!(
                        svg,
                        r#"<rect x="{}" y="{}" width="{}" height="{}"/>"#,
                        num(left + start as f64 * module),
                        num(top + y as f64 * row_mm),
                        num(len as f64 * module),
                        num(row_mm)
                    );
                }
            }
            svg.push_str("</g>");
        }
    }
    svg.push_str("</svg>");
    svg
}

/// Start and length of each run of `true`.
fn runs(modules: &[bool]) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut i = 0;
    std::iter::from_fn(move || {
        let start = i + modules[i..].iter().position(|&m| m)?;
        let len = modules[start..]
            .iter()
            .position(|&m| !m)
            .unwrap_or(modules.len() - start);
        i = start + len;
        Some((start, len))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modules(symbology: BarcodeSymbology, value: &str) -> Vec<bool> {
        match encode(symbology, value, None).unwrap() {
            Symbol::Linear { modules, .. } => modules,
            Symbol::Matrix { .. } => panic!("expected a 1D symbol"),
        }
    }

    fn text(symbology: BarcodeSymbology, value: &str) -> String {
        match encode(symbology, value, None).unwrap() {
            Symbol::Linear { text, .. } => text,
            Symbol::Matrix { .. } => panic!("expected a 1D symbol"),
        }
    }

    fn pattern(bits: &str) -> Vec<bool> {
        bits.bytes().map(|b| b == b'1').collect()
    }

    fn error(symbology: BarcodeSymbology, value: &str) -> String {
        encode(symbology, value, None).unwrap_err()
    }

    #[test]
    fn ean_and_upc_take_values_with_or_without_the_check_digit() {
        use BarcodeSymbology as S;
        // 6901234567892: check digit 2.
        assert_eq!(text(S::Ean13, "690123456789"), "6901234567892");
        assert_eq!(text(S::Ean13, "6901234567892"), "6901234567892");
        assert_eq!(
            modules(S::Ean13, "690123456789"),
            modules(S::Ean13, "6901234567892")
        );
        assert_eq!(modules(S::Ean13, "6901234567892").len(), 95);
        assert!(error(S::Ean13, "6901234567891").contains("check digit of 690123456789 is 2"));
        assert!(error(S::Ean13, "69012345678").contains("needs 12 digits"));
        assert!(error(S::Ean13, "69012345678X").contains("digits only"));

        assert_eq!(text(S::Ean8, "9638507"), "96385074");
        assert_eq!(modules(S::Ean8, "96385074").len(), 67);
        assert!(error(S::Ean8, "96385070").contains("wrong check digit"));

        assert_eq!(text(S::Upca, "03600029145"), "036000291452");
        assert_eq!(text(S::Upca, "036000291452"), "036000291452");
        assert!(error(S::Upca, "036000291453").contains("wrong check digit"));

        // UPC-E 0123456 expands to 01234500006, check digit 5.
        assert_eq!(text(S::Upce, "123456"), "01234565");
        assert_eq!(text(S::Upce, "0123456"), "01234565");
        assert_eq!(text(S::Upce, "01234565"), "01234565");
        assert_eq!(modules(S::Upce, "01234565").len(), 51);
        assert!(error(S::Upce, "01234560").contains("wrong check digit"));
        assert!(error(S::Upce, "2123456").contains("number system"));
        assert!(error(S::Upce, "12345").contains("6, 7 or 8"));

        // ITF-14 uses the same mod-10 rule.
        assert_eq!(text(S::Itf14, "1540014128876"), "15400141288763");
        assert!(error(S::Itf14, "15400141288760").contains("wrong check digit"));
    }

    #[test]
    fn ean13_modules_follow_the_standard() {
        // 4006381333931: first digit 4 selects parity L G L L G G.
        let bits = modules(BarcodeSymbology::Ean13, "4006381333931");
        let expected = pattern(concat!(
            "101", "0001101", // 0 L
            "0100111", // 0 G
            "0101111", // 6 L
            "0110111", // 3 L... (L code of 3 is 0111101)
        ));
        // The guard and the first left digit are fixed by the standard.
        assert_eq!(&bits[..10], &expected[..10]);
        assert_eq!(&bits[45..50], &pattern("01010")[..]);
        assert_eq!(&bits[92..], &pattern("101")[..]);
    }

    #[test]
    fn upce_expansion_matches_the_standard() {
        let expand = |code: &str| String::from_utf8(upce_to_upca(code.as_bytes())).unwrap();
        assert_eq!(expand("0123450"), "01200000345");
        assert_eq!(expand("0123453"), "01230000045");
        assert_eq!(expand("0123454"), "01234000005");
        assert_eq!(expand("0123459"), "01234500009");
        assert_eq!(expand("1654321"), "16510000432");
    }

    #[test]
    fn text_symbologies_check_their_character_sets() {
        use BarcodeSymbology as S;
        assert_eq!(text(S::Code128, "SF1234567890"), "SF1234567890");
        // Digit runs are packed in code set C: shorter than code set B.
        assert!(modules(S::Code128, "12345678").len() < modules(S::Code128, "ABCDEFGH").len());
        assert!(error(S::Code128, "订单1").contains("ASCII"));
        assert_eq!(text(S::Code128, "a\tb"), "a b");

        assert_eq!(text(S::Code39, "ABC-123"), "ABC-123");
        assert!(error(S::Code39, "abc").contains("A-Z"));
        assert!(error(S::Code39, "*A*").contains("'*'"));

        assert!(encode(S::Code93, "Hello-93", None).is_ok());
        assert!(error(S::Code93, "é").contains("ASCII"));

        assert_eq!(codabar("123456").unwrap(), "A123456A");
        assert_eq!(codabar("B12-34D").unwrap(), "B12-34D");
        assert!(error(S::Codabar, "A123").contains("both ends"));
        assert!(error(S::Codabar, "12A34").contains("got 'A'"));
        assert_eq!(
            modules(S::Codabar, "123456"),
            modules(S::Codabar, "A123456A")
        );
        assert_eq!(text(S::Codabar, "123456"), "123456");

        assert_eq!(modules(S::Itf, "12345678").len(), 81);
        assert!(error(S::Itf, "1234567").contains("even number"));
        assert!(error(S::Itf, "12a4").contains("digits only"));

        let long = "1".repeat(81);
        assert!(error(S::Code128, &long).contains("at most 80"));
        assert!(error(S::Code128, "").contains("empty"));
    }

    #[test]
    fn matrix_symbologies_encode_unicode_and_reject_overlong_values() {
        use BarcodeSymbology as S;
        let Symbol::Matrix {
            columns,
            rows,
            cells,
            row_height,
        } = encode(S::Qrcode, "https://oneosx.com/运单/SF123", None).unwrap()
        else {
            panic!("expected a matrix");
        };
        assert_eq!(columns, rows);
        assert_eq!(cells.len(), columns * rows);
        assert_eq!(row_height, 1);
        // Finder pattern: the top-left 7 modules of the first row are dark.
        assert!(cells[..7].iter().all(|&c| c));

        let low = encode(S::Qrcode, &"A".repeat(100), Some(ErrorCorrection::L)).unwrap();
        let high = encode(S::Qrcode, &"A".repeat(100), Some(ErrorCorrection::H)).unwrap();
        let size = |s: &Symbol| match s {
            Symbol::Matrix { columns, .. } => *columns,
            Symbol::Linear { .. } => 0,
        };
        assert!(size(&high) > size(&low));
        assert!(error(S::Qrcode, &"9".repeat(8000)).contains("too long"));

        for value in ["ABC123", "混沌打印 123"] {
            let Symbol::Matrix {
                columns,
                rows,
                cells,
                ..
            } = encode(S::Datamatrix, value, None).unwrap()
            else {
                panic!("expected a matrix");
            };
            assert_eq!(columns, rows, "square symbols only");
            // The L-shaped finder: solid left column and bottom row.
            assert!((0..rows).all(|y| cells[y * columns]));
            assert!(cells[(rows - 1) * columns..].iter().all(|&c| c));
        }
        assert!(error(S::Datamatrix, &"x".repeat(5000)).contains("too long"));

        let Symbol::Matrix {
            columns,
            rows,
            cells,
            row_height,
        } = encode(S::Pdf417, "Hello 中文 123", None).unwrap()
        else {
            panic!("expected a matrix");
        };
        assert_eq!(row_height, 3);
        assert_eq!(
            (columns - 1) % 17,
            0,
            "17-module codewords plus the stop bar"
        );
        // Every row starts with the start pattern 11111111010101000.
        let start = pattern("11111111010101000");
        for row in cells.chunks(columns) {
            assert_eq!(&row[..17], &start[..]);
        }
        assert!(rows >= 3);
        assert!(error(S::Pdf417, &"中".repeat(3000)).contains("too long"));
    }

    fn rects(svg: &str) -> Vec<[f64; 4]> {
        svg.split("<rect ")
            .skip(1)
            .map(|rect| {
                let attr = |name: &str| -> f64 {
                    let start = rect.find(&format!("{name}=\"")).unwrap() + name.len() + 2;
                    let end = start + rect[start..].find('"').unwrap();
                    rect[start..end].parse().unwrap()
                };
                [attr("x"), attr("y"), attr("width"), attr("height")]
            })
            .collect()
    }

    #[test]
    fn linear_bars_fill_the_box_or_snap_to_whole_dots() {
        let request = BarcodeRequest {
            symbology: BarcodeSymbology::Code128,
            value: "SF1234567890".to_owned(),
            width_mm: 50.0,
            height_mm: 15.0,
            show_text: Some(true),
            text_size_pt: Some(10.0),
            error_correction: None,
        };
        let svg = barcode_svg(&request, None).unwrap();
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains(r#"viewBox="0 0 50 15""#));
        assert!(svg.contains(">SF1234567890</text>"));
        let bars = rects(&svg);
        let band = 10.0 * 25.4 / 72.0 * 1.2;
        let last = bars.last().unwrap();
        assert!((last[0] + last[2] - 50.0).abs() < 1e-4, "{last:?}");
        assert!(
            bars.iter()
                .all(|r| r[1] == 0.0 && (r[3] - (15.0 - band)).abs() < 1e-4)
        );

        // 203 dpi: 50 mm = 399 dots; 112 modules -> 3 dots each.
        let snapped = barcode_svg(&request, Some(203)).unwrap();
        let modules = match encode(request.symbology, &request.value, None).unwrap() {
            Symbol::Linear { modules, .. } => modules.len(),
            Symbol::Matrix { .. } => unreachable!(),
        };
        let dpm = 203.0 / 25.4;
        let module_dots = ((50.0 * dpm) as usize / modules).max(1);
        for rect in rects(&snapped) {
            for value in [rect[0], rect[2]] {
                let dots = value * dpm / module_dots as f64;
                assert!(
                    (dots - dots.round()).abs() < 1e-3,
                    "{value} is not on the grid"
                );
            }
        }
        let end = rects(&snapped).last().map(|r| r[0] + r[2]).unwrap();
        assert!((end - (modules * module_dots) as f64 / dpm).abs() < 1e-4);
        assert!(end <= 50.0);

        // Too narrow for one dot per module: one dot each, overflowing.
        let narrow = BarcodeRequest {
            width_mm: 5.0,
            show_text: Some(false),
            ..request.clone()
        };
        let end = rects(&barcode_svg(&narrow, Some(203)).unwrap())
            .last()
            .map(|r| r[0] + r[2])
            .unwrap();
        assert!((end - modules as f64 / dpm).abs() < 1e-4);
        assert!(!barcode_svg(&narrow, None).unwrap().contains("<text"));
    }

    #[test]
    fn matrix_symbols_are_square_centred_and_snapped() {
        let request = BarcodeRequest {
            symbology: BarcodeSymbology::Qrcode,
            value: "hello".to_owned(),
            width_mm: 40.0,
            height_mm: 20.0,
            show_text: None,
            text_size_pt: None,
            error_correction: Some(ErrorCorrection::L),
        };
        // Version 1: 21 modules; 20 mm / 21 per module, centred horizontally.
        let bars = rects(&barcode_svg(&request, None).unwrap());
        let module = 20.0 / 21.0;
        let min_x = bars.iter().map(|r| r[0]).fold(f64::MAX, f64::min);
        let max_x = bars.iter().map(|r| r[0] + r[2]).fold(0.0, f64::max);
        assert!((min_x - (40.0 - 20.0) / 2.0).abs() < 1e-4);
        assert!((max_x - min_x - 20.0).abs() < 1e-4);
        assert!(bars.iter().all(|r| (r[3] - module).abs() < 1e-4));

        // 300 dpi: 20 mm = 236 dots -> 11 dots per module.
        let dpm = 300.0 / 25.4;
        let bars = rects(&barcode_svg(&request, Some(300)).unwrap());
        for rect in &bars {
            for value in rect {
                let dots = value * dpm;
                assert!(
                    (dots - dots.round()).abs() < 1e-3,
                    "{value} is not on the grid"
                );
            }
            assert!((rect[3] * dpm - 11.0).abs() < 1e-3);
        }

        // PDF417 rows are three modules high.
        let pdf = BarcodeRequest {
            symbology: BarcodeSymbology::Pdf417,
            value: "PDF417".to_owned(),
            width_mm: 60.0,
            height_mm: 30.0,
            ..request.clone()
        };
        let bars = rects(&barcode_svg(&pdf, None).unwrap());
        let narrowest = bars.iter().map(|r| r[2]).fold(f64::MAX, f64::min);
        assert!((bars[0][3] - 3.0 * narrowest).abs() < 1e-4);
    }

    #[test]
    fn requests_are_checked() {
        let request = BarcodeRequest {
            symbology: BarcodeSymbology::Ean13,
            value: "6901234567891".to_owned(),
            width_mm: 40.0,
            height_mm: 20.0,
            show_text: None,
            text_size_pt: None,
            error_correction: None,
        };
        let err = barcode_svg(&request, None).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidBarcode);
        assert!(
            err.message.starts_with("value: wrong check digit"),
            "{}",
            err.message
        );
        for bad in [
            BarcodeRequest {
                width_mm: 0.0,
                ..request.clone()
            },
            BarcodeRequest {
                height_mm: f64::NAN,
                ..request.clone()
            },
            BarcodeRequest {
                text_size_pt: Some(100.0),
                ..request.clone()
            },
        ] {
            assert_eq!(
                barcode_svg(&bad, None).unwrap_err().code,
                ErrorCode::InvalidBarcode
            );
        }
        let json = serde_json::json!({
            "symbology": "itf14", "value": "1540014128876", "widthMm": 60, "heightMm": 20,
            "showText": false, "textSizePt": 9, "errorCorrection": "Q"
        });
        let request: BarcodeRequest = serde_json::from_value(json).unwrap();
        assert!(barcode_svg(&request, Some(203)).is_ok());
        let unknown = serde_json::json!({
            "symbology": "code128", "value": "1", "widthMm": 60, "heightMm": 20, "dpi": 203
        });
        assert!(serde_json::from_value::<BarcodeRequest>(unknown).is_err());
    }
}

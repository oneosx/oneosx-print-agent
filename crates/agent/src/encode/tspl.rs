//! TSPL commands for [`LabelTemplate`]s and 1-bit pages.
//!
//! Labels (CRLF line endings, text in the profile encoding):
//!
//! ```text
//! SIZE <w> mm,<h> mm
//! GAP <g> mm,0 mm
//! SPEED <s>                                               (calibration speed)
//! DENSITY <d>                                             (calibration darkness)
//! DIRECTION 1                                             (DIRECTION 0 upside down)
//! REFERENCE 0,0
//! CLS
//! TEXT x,y,"TSS24.BF2",0,<2m>,<2m>,"<title row>"          (per wrapped row)
//! BARCODE x,y,"128",<12 mm>,1,0,<narrow>,<2 narrow>,"<value>"
//!   or QRCODE x,y,M,<cell>,A,0,"<value>"
//! TEXT x,y,"TSS24.BF2",0,<m>,<m>,"<body row>"             (per wrapped row)
//! PRINT 1,<copies>
//! ```
//!
//! Pages are the same frame around one `BITMAP 0,0,<width bytes>,<height>,0,`
//! command followed by the raw rows, where a `0` bit prints. Continuous
//! media use `GAP 0,0` and the page height. Pages are always `DIRECTION 1`:
//! the bitmap itself is already turned for upside-down printing.
//!
//! Calibration: offsets are added to every label coordinate (see
//! [`super::encode_label`]); `rotate180` prints with `DIRECTION 0`, which
//! turns the whole label frame, so coordinates and offsets stay relative to
//! the content as it is read. `DENSITY` takes the darkness 0..=15 as is and
//! `SPEED` the speed in inches per second; printers clamp it to their model
//! range. Both are printer settings that stay in effect after the job.
//!
//! Millimetre values are written as integers when whole and with one
//! decimal otherwise. Every coordinate is computed from millimetres and the
//! dpi; see [`super::encode_label`] for the layout rules.

use std::io::Write as _;
use std::ops::Range;

use super::label::{Dialect, Geometry, Tenths};
use super::{PrintSettings, TextEncoding};
use crate::error::AgentError;
use crate::model::{Calibration, LabelTemplate, Media};
use crate::raster::Bitmap;

/// Built-in simplified Chinese font, GBK encoded.
const FONT: &str = "TSS24.BF2";

/// Renders `label` as TSPL commands in the profile encoding.
pub(super) fn render(
    label: &LabelTemplate,
    copies: u16,
    dpi: u16,
    calibration: &Calibration,
    text: TextEncoding<'_>,
) -> Result<Vec<u8>, AgentError> {
    super::label::render(label, copies, dpi, calibration, text, &mut Tspl { text })
}

/// Writes the settings, orientation and reference point, then clears the
/// image buffer.
fn setup(out: &mut Vec<u8>, settings: PrintSettings, rotate180: bool) {
    if let Some(speed) = settings.speed {
        let _ = write!(out, "SPEED {speed}\r\n");
    }
    if let Some(darkness) = settings.darkness {
        let _ = write!(out, "DENSITY {darkness}\r\n");
    }
    let direction = if rotate180 { 0 } else { 1 };
    let _ = write!(out, "DIRECTION {direction}\r\nREFERENCE 0,0\r\nCLS\r\n");
}

struct Tspl<'a> {
    text: TextEncoding<'a>,
}

impl Tspl<'_> {
    fn literal(&self, out: &mut Vec<u8>, text: &str) -> Result<(), AgentError> {
        let mut literal = String::with_capacity(text.len() + 2);
        push_literal(&mut literal, text);
        out.extend_from_slice(&self.text.encode(&literal)?);
        out.extend_from_slice(b"\r\n");
        Ok(())
    }
}

impl Dialect for Tspl<'_> {
    fn begin(&mut self, out: &mut Vec<u8>, geometry: &Geometry) -> Result<(), AgentError> {
        let Geometry {
            width, height, gap, ..
        } = geometry;
        let _ = write!(out, "SIZE {width} mm,{height} mm\r\nGAP {gap} mm,0 mm\r\n");
        setup(out, PrintSettings::of(geometry), geometry.rotate180);
        Ok(())
    }

    fn text(
        &mut self,
        out: &mut Vec<u8>,
        x: u32,
        y: u32,
        multiplier: u32,
        row: &str,
    ) -> Result<(), AgentError> {
        let _ = write!(out, "TEXT {x},{y},\"{FONT}\",0,{multiplier},{multiplier},");
        self.literal(out, row)
    }

    fn code128(
        &mut self,
        out: &mut Vec<u8>,
        x: u32,
        y: u32,
        bar_height: u32,
        narrow: u32,
        value: &str,
    ) -> Result<(), AgentError> {
        let _ = write!(
            out,
            "BARCODE {x},{y},\"128\",{bar_height},1,0,{narrow},{},",
            narrow * 2
        );
        self.literal(out, value)
    }

    fn qr(
        &mut self,
        out: &mut Vec<u8>,
        x: u32,
        y: u32,
        cell: u32,
        _side: u32,
        value: &str,
    ) -> Result<(), AgentError> {
        let _ = write!(out, "QRCODE {x},{y},M,{cell},A,0,");
        self.literal(out, value)
    }

    fn end(&mut self, out: &mut Vec<u8>, geometry: &Geometry) -> Result<(), AgentError> {
        let _ = write!(out, "PRINT 1,{}\r\n", geometry.copies);
        Ok(())
    }
}

/// Appends one page printing `bitmap` `copies` times; returns where the
/// count digits are.
pub(super) fn bitmap_page(
    out: &mut Vec<u8>,
    bitmap: &Bitmap,
    media: &Media,
    dpi: u16,
    settings: PrintSettings,
    copies: u16,
) -> Range<usize> {
    let width = Tenths::round(f64::from(media.width_mm));
    let _ = match media.height_mm {
        Some(height) => write!(
            out,
            "SIZE {width} mm,{} mm\r\nGAP {} mm,0 mm\r\n",
            Tenths::round(f64::from(height)),
            Tenths::round(f64::from(media.gap_mm))
        ),
        None => write!(
            out,
            "SIZE {width} mm,{} mm\r\nGAP 0,0\r\n",
            Tenths::ceil(f64::from(bitmap.height) * 25.4 / f64::from(dpi))
        ),
    };
    setup(out, settings, false);
    let _ = write!(out, "BITMAP 0,0,{},{},0,", bitmap.stride, bitmap.height);
    // TSPL bitmaps print `0` bits.
    out.extend(bitmap.bits.iter().map(|byte| !byte));
    out.extend_from_slice(b"\r\nPRINT 1,");
    let start = out.len();
    let _ = write!(out, "{copies}");
    let count = start..out.len();
    out.extend_from_slice(b"\r\n");
    count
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

#[cfg(test)]
mod tests {
    use super::super::{PrintSettings, encode_label};
    use super::bitmap_page;
    use crate::error::ErrorCode;
    use crate::model::{
        Barcode, BarcodeKind, Calibration, CommandLanguage, LabelTemplate, Media, PrinterProfile,
    };
    use crate::raster::Bitmap;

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
    fn profiles_without_a_language_are_refused() {
        let mut template = label(60.0, 40.0);
        template.lines = lines(&["x"]);
        let profile = PrinterProfile {
            language: CommandLanguage::None,
            ..PrinterProfile::default()
        };
        assert_eq!(
            error(&template, 1, &profile).0,
            ErrorCode::UnsupportedLanguage
        );
    }

    fn bitmap(width: u32, rows: &[&[u8]]) -> Bitmap {
        Bitmap {
            width,
            height: rows.len() as u32,
            stride: width.div_ceil(8) as usize,
            bits: rows.concat(),
        }
    }

    #[test]
    fn bitmap_page_inverts_bits_inside_the_label_frame() {
        let media = Media {
            width_mm: 76.2,
            height_mm: Some(50.0),
            gap_mm: 2.0,
        };
        let page = bitmap(10, &[&[0x80, 0x40], &[0x00, 0xC0]]);
        let mut out = Vec::new();
        bitmap_page(&mut out, &page, &media, 203, PrintSettings::default(), 3);
        let mut expected = b"SIZE 76.2 mm,50 mm\r\nGAP 2 mm,0 mm\r\nDIRECTION 1\r\nREFERENCE 0,0\r\nCLS\r\nBITMAP 0,0,2,2,0,".to_vec();
        expected.extend_from_slice(&[0x7F, 0xBF, 0xFF, 0x3F]);
        expected.extend_from_slice(b"\r\nPRINT 1,3\r\n");
        assert_eq!(out, expected);
    }

    #[test]
    fn continuous_bitmap_page_takes_the_bitmap_height() {
        // 400 rows at 203 dpi are 50.05 mm, rounded up to 50.1 mm.
        let media = Media {
            width_mm: 80.0,
            height_mm: None,
            gap_mm: 3.0,
        };
        let page = Bitmap {
            width: 8,
            height: 400,
            stride: 1,
            bits: vec![0xFF; 400],
        };
        let mut out = Vec::new();
        bitmap_page(&mut out, &page, &media, 203, PrintSettings::default(), 1);
        let header = b"SIZE 80 mm,50.1 mm\r\nGAP 0,0\r\nDIRECTION 1\r\nREFERENCE 0,0\r\nCLS\r\nBITMAP 0,0,1,400,0,";
        assert!(out.starts_with(header));
        assert!(
            out[header.len()..header.len() + 400]
                .iter()
                .all(|&b| b == 0)
        );
        assert_eq!(&out[header.len() + 400..], b"\r\nPRINT 1,1\r\n");
    }

    #[test]
    fn calibration_moves_turns_and_sets_the_printer() {
        let mut template = label(60.0, 40.0);
        template.title = Some("Hello".to_owned());
        template.lines = lines(&["World"]);
        let calibrated = PrinterProfile {
            calibration: Calibration {
                // 2 mm = 16 dots, -1.5 mm = -12 dots at 203 dpi.
                offset_x_mm: 2.0,
                offset_y_mm: -1.5,
                // Scale never applies to native labels.
                scale_x_percent: 105.0,
                scale_y_percent: 95.0,
                rotate180: true,
                darkness: Some(12),
                speed: Some(4),
            },
            ..profile(203)
        };
        let expected = "SIZE 60 mm,40 mm\r\nGAP 3 mm,0 mm\r\n\
             SPEED 4\r\nDENSITY 12\r\nDIRECTION 0\r\nREFERENCE 0,0\r\nCLS\r\n\
             TEXT 40,12,\"TSS24.BF2\",0,2,2,\"Hello\"\r\n\
             TEXT 40,76,\"TSS24.BF2\",0,1,1,\"World\"\r\n\
             PRINT 1,1\r\n";
        let bytes = encode_label(&template, 1, &calibrated).unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), expected);

        // Negative offsets stop at the label edge; elements keep their
        // spacing.
        let past_edge = PrinterProfile {
            calibration: Calibration {
                offset_x_mm: -20.0,
                offset_y_mm: -4.0,
                ..Calibration::default()
            },
            ..profile(203)
        };
        let text = String::from_utf8(encode_label(&template, 1, &past_edge).unwrap()).unwrap();
        assert!(text.starts_with(HEADER_60X40), "{text}");
        assert!(
            text.contains("TEXT 0,0,\"TSS24.BF2\",0,2,2,\"Hello\""),
            "{text}"
        );
        assert!(
            text.contains("TEXT 0,56,\"TSS24.BF2\",0,1,1,\"World\""),
            "{text}"
        );
    }

    #[test]
    fn bitmap_page_carries_darkness_and_speed() {
        let media = Media {
            width_mm: 40.0,
            height_mm: Some(30.0),
            gap_mm: 2.0,
        };
        let page = bitmap(8, &[&[0xFF]]);
        let mut out = Vec::new();
        let settings = PrintSettings {
            darkness: Some(0),
            speed: Some(14),
        };
        bitmap_page(&mut out, &page, &media, 203, settings, 1);
        assert_eq!(
            out,
            b"SIZE 40 mm,30 mm\r\nGAP 2 mm,0 mm\r\nSPEED 14\r\nDENSITY 0\r\nDIRECTION 1\r\nREFERENCE 0,0\r\nCLS\r\nBITMAP 0,0,1,1,0,\x00\r\nPRINT 1,1\r\n"
        );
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

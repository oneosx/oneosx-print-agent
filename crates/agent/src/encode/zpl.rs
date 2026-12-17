//! ZPL II commands for [`LabelTemplate`]s and 1-bit pages.
//!
//! Labels (CRLF between commands, text in the profile encoding):
//!
//! ```text
//! ~SD<2d>                                (calibration darkness d, two digits)
//! ^XA
//! ^CI28                                  (utf-8; ^CI0 otherwise)
//! ^PW<width dots>
//! ^LL<height dots>
//! ^LH0,0
//! ^PR<s>                                 (calibration speed s)
//! ^POI                                   (calibration rotate180)
//! ^FOx,y^A0N,<24m>,<16m>^FH^FD<row>^FS     (per wrapped row)
//! ^FOx,y^BY<narrow>^BCN,<12 mm>,Y,N,N^FH^FD<value>^FS
//!   or ^FOx,y^BQN,2,<cell>^FH^FDMA,<value>^FS
//! ^PQ<copies>
//! ^XZ
//! ^XA^PON^XZ                             (after ^POI)
//! ```
//!
//! Field data passes through `^FH`: the bytes `^`, `~` and `_` are written as
//! `_5E`, `_7E` and `_5F`, so neither user text nor multi-byte trail bytes
//! can start a command. Code128 data additionally writes `>` as the
//! invocation code `><`.
//!
//! Text uses the scalable font 0 with a width of two thirds of the height,
//! which keeps every Latin glyph of the built-in font within the 12-dot
//! (per multiplier) layout budget. Font 0 has no CJK glyphs: CJK text needs a
//! printer with a CJK font assigned to font 0 (`^CW`).
//!
//! Pages are `^XA^PW<w>^LL<h>^LH0,0^FO0,0^GFA,<total>,<total>,<row bytes>,<data>^FS^PQ<copies>^XZ`
//! with the rows in compressed ASCII hex, `1` = black, preceded by `~SD<2d>`
//! and with `^PR<s>` after `^XA` when calibrated.
//!
//! Calibration: offsets are added to every `^FO` (see
//! [`super::encode_label`]). `^POI` turns the whole format, so coordinates
//! stay relative to the content as it is read; the printer keeps `^PO`
//! until told otherwise, so an empty format (which prints nothing) restores
//! `^PON` afterwards. `~SD` takes darkness 0..=30, twice the calibration's
//! 0..=15; `^PR` takes the speed in inches per second (1..=14). The printer
//! keeps darkness and speed after the job.

use std::io::Write as _;
use std::ops::Range;

use super::label::{Dialect, GLYPH_DOTS, Geometry};
use super::{PrintSettings, TextEncoding};
use crate::error::AgentError;
use crate::model::{Calibration, LabelTemplate};
use crate::raster::Bitmap;

/// Largest `^BQ` magnification.
const MAX_QR_MAGNIFICATION: u32 = 10;
/// Largest `^BY` module width.
const MAX_MODULE_WIDTH: u32 = 10;

const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// Renders `label` as ZPL commands in the profile encoding.
pub(super) fn render(
    label: &LabelTemplate,
    copies: u16,
    dpi: u16,
    calibration: &Calibration,
    text: TextEncoding<'_>,
) -> Result<Vec<u8>, AgentError> {
    super::label::render(label, copies, dpi, calibration, text, &mut Zpl { text })
}

/// `~SD` before a format: an immediate command, not part of it.
fn darkness(out: &mut Vec<u8>, settings: PrintSettings, line_end: &str) {
    if let Some(darkness) = settings.darkness {
        let _ = write!(out, "~SD{:02}{line_end}", u32::from(darkness) * 2);
    }
}

/// `^PR` inside a format.
fn speed(out: &mut Vec<u8>, settings: PrintSettings, line_end: &str) {
    if let Some(speed) = settings.speed {
        let _ = write!(out, "^PR{speed}{line_end}");
    }
}

struct Zpl<'a> {
    text: TextEncoding<'a>,
}

impl Zpl<'_> {
    /// Writes `^FH^FD<data>^FS` and the line end.
    fn field_data(
        &self,
        out: &mut Vec<u8>,
        prefix: &str,
        value: &str,
        code128: bool,
    ) -> Result<(), AgentError> {
        out.extend_from_slice(b"^FH^FD");
        out.extend_from_slice(prefix.as_bytes());
        for byte in self.text.encode(value)? {
            match byte {
                b'^' | b'~' | b'_' => {
                    out.push(b'_');
                    out.push(HEX[usize::from(byte >> 4)]);
                    out.push(HEX[usize::from(byte & 0x0F)]);
                }
                b'>' if code128 => out.extend_from_slice(b"><"),
                byte => out.push(byte),
            }
        }
        out.extend_from_slice(b"^FS\r\n");
        Ok(())
    }
}

impl Dialect for Zpl<'_> {
    const MAX_NARROW: u32 = MAX_MODULE_WIDTH;
    const MAX_QR_CELL: u32 = MAX_QR_MAGNIFICATION;

    fn begin(&mut self, out: &mut Vec<u8>, geometry: &Geometry) -> Result<(), AgentError> {
        let charset = if self.text.is_utf8() { 28 } else { 0 };
        let settings = PrintSettings::of(geometry);
        darkness(out, settings, "\r\n");
        let _ = write!(
            out,
            "^XA\r\n^CI{charset}\r\n^PW{}\r\n^LL{}\r\n^LH0,0\r\n",
            geometry.width_dots, geometry.height_dots
        );
        speed(out, settings, "\r\n");
        if geometry.rotate180 {
            out.extend_from_slice(b"^POI\r\n");
        }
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
        let height = GLYPH_DOTS * multiplier;
        let _ = write!(out, "^FO{x},{y}^A0N,{height},{}", height * 2 / 3);
        self.field_data(out, "", row, false)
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
        let _ = write!(out, "^FO{x},{y}^BY{narrow}^BCN,{bar_height},Y,N,N");
        self.field_data(out, "", value, true)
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
        let _ = write!(out, "^FO{x},{y}^BQN,2,{cell}");
        // Error correction M, automatic input mode.
        self.field_data(out, "MA,", value, false)
    }

    fn end(&mut self, out: &mut Vec<u8>, geometry: &Geometry) -> Result<(), AgentError> {
        let _ = write!(out, "^PQ{}\r\n^XZ\r\n", geometry.copies);
        if geometry.rotate180 {
            out.extend_from_slice(b"^XA^PON^XZ\r\n");
        }
        Ok(())
    }
}

/// Appends one label format printing `bitmap` `copies` times; returns where
/// the count digits are.
pub(super) fn bitmap_page(
    out: &mut Vec<u8>,
    bitmap: &Bitmap,
    settings: PrintSettings,
    copies: u16,
) -> Range<usize> {
    let total = bitmap.stride * bitmap.height as usize;
    darkness(out, settings, "");
    out.extend_from_slice(b"^XA");
    speed(out, settings, "");
    let _ = write!(
        out,
        "^PW{}^LL{}^LH0,0^FO0,0^GFA,{total},{total},{},",
        bitmap.width, bitmap.height, bitmap.stride
    );
    compress(out, bitmap);
    out.extend_from_slice(b"^FS^PQ");
    let start = out.len();
    let _ = write!(out, "{copies}");
    let count = start..out.len();
    out.extend_from_slice(b"^XZ");
    count
}

/// Writes the rows in ZPL compressed ASCII hex: `:` repeats the previous
/// row, `,` ends a row whose remaining digits are all `0`, and runs of a
/// digit are prefixed with a repeat count (`G`..`Y` = 1..19, `g`..`z` =
/// 20..400 in steps of 20, summed).
fn compress(out: &mut Vec<u8>, bitmap: &Bitmap) {
    if bitmap.stride == 0 {
        return;
    }
    let mut previous: Option<&[u8]> = None;
    let mut digits = Vec::with_capacity(bitmap.stride * 2);
    for row in bitmap.bits.chunks_exact(bitmap.stride) {
        if previous == Some(row) {
            out.push(b':');
            continue;
        }
        previous = Some(row);
        digits.clear();
        for byte in row {
            digits.push(HEX[usize::from(byte >> 4)]);
            digits.push(HEX[usize::from(byte & 0x0F)]);
        }
        let significant = digits.iter().rposition(|&d| d != b'0').map_or(0, |i| i + 1);
        let mut rest = &digits[..significant];
        while let Some(&digit) = rest.first() {
            let run = rest.iter().take_while(|&&d| d == digit).count();
            push_count(out, run);
            out.push(digit);
            rest = &rest[run..];
        }
        if significant < digits.len() {
            out.push(b',');
        }
    }
}

/// Repeat count prefix for a run of `run` equal digits (none for 1).
fn push_count(out: &mut Vec<u8>, mut run: usize) {
    if run == 1 {
        return;
    }
    while run >= 400 {
        out.push(b'z');
        run -= 400;
    }
    if run >= 20 {
        // `g` = 20 ... `y` = 380; `run / 20` is 1..=19 here.
        out.push(b'g' + (run / 20 - 1) as u8);
        run %= 20;
    }
    if run > 0 {
        out.push(b'G' + (run - 1) as u8);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{PrintSettings, encode_label};
    use super::{bitmap_page, compress, push_count};
    use crate::error::ErrorCode;
    use crate::model::{
        Barcode, BarcodeKind, Calibration, CommandLanguage, LabelTemplate, PrinterProfile,
    };
    use crate::raster::Bitmap;

    fn profile(encoding: &str) -> PrinterProfile {
        PrinterProfile {
            language: CommandLanguage::Zpl,
            dpi: 203,
            encoding: encoding.to_owned(),
            media: None,
            calibration: Default::default(),
        }
    }

    fn label() -> LabelTemplate {
        LabelTemplate {
            width_mm: 60.0,
            height_mm: 40.0,
            gap_mm: 3.0,
            title: None,
            barcode: None,
            lines: Vec::new(),
        }
    }

    fn counted(run: usize) -> String {
        let mut out = Vec::new();
        push_count(&mut out, run);
        String::from_utf8(out).unwrap()
    }

    fn compressed(width: u32, bits: &[u8]) -> String {
        let stride = width.div_ceil(8) as usize;
        let bitmap = Bitmap {
            width,
            height: (bits.len() / stride) as u32,
            stride,
            bits: bits.to_vec(),
        };
        let mut out = Vec::new();
        compress(&mut out, &bitmap);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn repeat_counts() {
        assert_eq!(counted(1), "");
        assert_eq!(counted(2), "H");
        assert_eq!(counted(19), "Y");
        assert_eq!(counted(20), "g");
        assert_eq!(counted(21), "gG");
        assert_eq!(counted(399), "yY");
        assert_eq!(counted(400), "z");
        assert_eq!(counted(845), "zzhK");
    }

    #[test]
    fn rows_are_run_length_encoded() {
        // Row 1: FF FF 0F 00 -> "FFFF0F00": 4 F, 0, F, rest zero.
        // Row 2: identical -> ":".
        // Row 3: all zero -> ",".
        // Row 4: 12 34 56 78 -> no runs, no zero tail.
        // Row 5: 00 00 00 01 -> 7 zeros then 1.
        let bits = [
            0xFF, 0xFF, 0x0F, 0x00, //
            0xFF, 0xFF, 0x0F, 0x00, //
            0x00, 0x00, 0x00, 0x00, //
            0x12, 0x34, 0x56, 0x78, //
            0x00, 0x00, 0x00, 0x01,
        ];
        assert_eq!(compressed(32, &bits), "JF0F,:,12345678M01");
    }

    #[test]
    fn long_runs_use_lower_case_counts() {
        // Row 1: 60 bytes of 0xA5, alternating digits without runs.
        // Row 2: 60 bytes of 0xFF, 120 Fs = "l" (120) + "F".
        // Row 3: 0xFF then 59 zero bytes: "H" (2) + "F", zero tail.
        let mut bits = vec![0xA5; 60];
        bits.extend_from_slice(&[0xFF; 60]);
        bits.push(0xFF);
        bits.extend_from_slice(&[0; 59]);
        assert_eq!(compressed(480, &bits), format!("{}lFHF,", "A5".repeat(60)));
    }

    #[test]
    fn bitmap_page_frame() {
        let bitmap = Bitmap {
            width: 12,
            height: 2,
            stride: 2,
            bits: vec![0xF0, 0x10, 0xF0, 0x10],
        };
        let mut out = Vec::new();
        bitmap_page(&mut out, &bitmap, PrintSettings::default(), 2);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "^XA^PW12^LL2^LH0,0^FO0,0^GFA,4,4,2,F01,:^FS^PQ2^XZ"
        );

        let mut out = Vec::new();
        let settings = PrintSettings {
            darkness: Some(4),
            speed: Some(3),
        };
        bitmap_page(&mut out, &bitmap, settings, 1);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "~SD08^XA^PR3^PW12^LL2^LH0,0^FO0,0^GFA,4,4,2,F01,:^FS^PQ1^XZ"
        );
    }

    #[test]
    fn calibration_moves_turns_and_sets_the_printer() {
        let mut template = label();
        template.title = Some("Hello".to_owned());
        let calibrated = PrinterProfile {
            calibration: Calibration {
                // -1 mm = -8 dots, 0.5 mm = 4 dots at 203 dpi.
                offset_x_mm: -1.0,
                offset_y_mm: 0.5,
                rotate180: true,
                darkness: Some(15),
                speed: Some(6),
                ..Calibration::default()
            },
            ..profile("gbk")
        };
        let bytes = encode_label(&template, 3, &calibrated).unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "~SD30\r\n^XA\r\n^CI0\r\n^PW480\r\n^LL320\r\n^LH0,0\r\n^PR6\r\n^POI\r\n\
             ^FO16,28^A0N,48,32^FH^FDHello^FS\r\n\
             ^PQ3\r\n^XZ\r\n^XA^PON^XZ\r\n"
        );
    }

    #[test]
    fn label_layout_matches_tspl() {
        let mut template = label();
        template.title = Some("Hello".to_owned());
        template.barcode = Some(Barcode {
            value: "A>B".to_owned(),
            kind: BarcodeKind::Code128,
        });
        template.lines = vec!["x^y~z_".to_owned()];
        let bytes = encode_label(&template, 2, &profile("gbk")).unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "^XA\r\n^CI0\r\n^PW480\r\n^LL320\r\n^LH0,0\r\n\
             ^FO24,24^A0N,48,32^FH^FDHello^FS\r\n\
             ^FO24,88^BY2^BCN,96,Y,N,N^FH^FDA><B^FS\r\n\
             ^FO24,224^A0N,24,16^FH^FDx_5Ey_7Ez_5F^FS\r\n\
             ^PQ2\r\n^XZ\r\n"
        );
    }

    #[test]
    fn gbk_trail_bytes_cannot_start_commands() {
        // 亊 is 0x81 0x7E and 乛 0x81 0x5E in GBK: trail bytes `~` and `^`.
        let mut template = label();
        template.lines = vec!["亊乛".to_owned()];
        let bytes = encode_label(&template, 1, &profile("gbk")).unwrap();
        let field = b"^FH^FD\x81_7E\x81_5E^FS";
        assert!(bytes.windows(field.len()).any(|w| w == field));
    }

    #[test]
    fn utf8_profiles_select_unicode_and_qr_uses_mode_prefix() {
        let mut template = label();
        template.barcode = Some(Barcode {
            value: "https://oneosx.com/t/SF123".to_owned(),
            kind: BarcodeKind::Qrcode,
        });
        template.lines = vec!["中".to_owned()];
        let bytes = encode_label(&template, 1, &profile("utf-8")).unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "^XA\r\n^CI28\r\n^PW480\r\n^LL320\r\n^LH0,0\r\n\
             ^FO24,24^BQN,2,4^FH^FDMA,https://oneosx.com/t/SF123^FS\r\n\
             ^FO24,140^A0N,24,16^FH^FD中^FS\r\n\
             ^PQ1\r\n^XZ\r\n"
        );
    }

    #[test]
    fn qr_magnification_is_capped() {
        // 0.5 mm is 12 dots at 600 dpi; ^BQ accepts at most 10.
        let mut template = label();
        template.barcode = Some(Barcode {
            value: "x".to_owned(),
            kind: BarcodeKind::Qrcode,
        });
        let profile = PrinterProfile {
            dpi: 600,
            ..profile("utf-8")
        };
        let text = String::from_utf8(encode_label(&template, 1, &profile).unwrap()).unwrap();
        assert!(text.contains("^BQN,2,10^"), "{text}");
    }

    #[test]
    fn layout_errors_are_shared() {
        let mut template = label();
        template.lines = vec!["x".to_owned(); 10];
        assert_eq!(
            encode_label(&template, 1, &profile("gbk"))
                .unwrap_err()
                .code,
            ErrorCode::LabelOverflow
        );
    }
}

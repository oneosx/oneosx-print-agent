//! CPCL commands for [`LabelTemplate`]s and 1-bit pages.
//!
//! Labels (CRLF line endings, text in the profile encoding):
//!
//! ```text
//! ! 0 <dpi> <dpi> <height dots> <copies>
//! PAGE-WIDTH <width dots>
//! TONE <t>                                (calibration darkness)
//! SPEED <level>                           (calibration speed)
//! SETMAG <m> <m>                          (when the multiplier changes)
//! TEXT 24 0 x y <row>                     (per wrapped row)
//! BARCODE-TEXT 7 0 0
//! BARCODE 128 <narrow> 1 <12 mm> x y <value>
//! BARCODE-TEXT OFF
//!   or BARCODE QR x y M 2 U <cell> / MA,<value> / ENDQR
//! SETMAG 0 0                              (after any SETMAG)
//! FORM
//! PRINT
//! ```
//!
//! Font 24 is the 24-dot font of Chinese CPCL printers (GBK, 12-dot ASCII);
//! `SETMAG` scales it. Command arguments end at the line end, so sanitized
//! text needs no quoting.
//!
//! Pages: `! 0 <dpi> <dpi> <h> <copies>`, `PAGE-WIDTH <w>`, `TONE`/`SPEED`
//! when calibrated, `EG <width bytes> <h> 0 0 <hex>` (`1` = black), `FORM`
//! for labels with a height (omitted for continuous media), `PRINT`.
//!
//! Calibration: offsets are added to every coordinate (see
//! [`super::encode_label`]). CPCL cannot turn a whole label, so upside-down
//! labels mirror every element through the label centre: text rows print
//! with `TEXT180` anchored at the mirrored corner, the human readable
//! Code128 text as `TEXT180 7 0` above the bars instead of `BARCODE-TEXT`
//! below them, and the bars and QR codes upright at their mirrored boxes
//! (both scan in any orientation). Code128 widths assume code set B, so a
//! printer that packs digits into code set C prints a narrower symbol
//! that keeps its mirrored left edge. Darkness 0..=15 maps to `TONE`
//! (-99..=200, 0 is the printer's default) with darkness 8 as 0, 12 tone
//! steps per darkness step below it and 25 above: 0 -> -96, 15 -> 175.
//! Speed in inches per second maps to the `SPEED` level 0..=5 as
//! `min(s, 6) - 1`. Both stay in effect after the job.

use std::io::Write as _;
use std::ops::Range;

use super::label::{Dialect, Geometry};
use super::{PrintSettings, TextEncoding};
use crate::error::AgentError;
use crate::model::{Calibration, LabelTemplate};
use crate::raster::Bitmap;

const HEX: &[u8; 16] = b"0123456789ABCDEF";
/// Width of a character of font 7 size 0, the human readable text of
/// barcodes.
const BARCODE_TEXT_DOTS: u32 = 12;

/// Renders `label` as CPCL commands in the profile encoding.
pub(super) fn render(
    label: &LabelTemplate,
    copies: u16,
    dpi: u16,
    calibration: &Calibration,
    text: TextEncoding<'_>,
) -> Result<Vec<u8>, AgentError> {
    let mut dialect = Cpcl {
        text,
        magnification: None,
        mirror: None,
    };
    super::label::render(label, copies, dpi, calibration, text, &mut dialect)
}

/// `TONE` and `SPEED` lines; see the module docs for the mapping.
fn settings(out: &mut Vec<u8>, settings: PrintSettings) {
    if let Some(darkness) = settings.darkness {
        let steps = i32::from(darkness) - 8;
        let tone = if steps < 0 { steps * 12 } else { steps * 25 };
        let _ = write!(out, "TONE {tone}\r\n");
    }
    if let Some(speed) = settings.speed {
        let _ = write!(out, "SPEED {}\r\n", speed.clamp(1, 6) - 1);
    }
}

struct Cpcl<'a> {
    text: TextEncoding<'a>,
    magnification: Option<u32>,
    /// Label width and height in dots when printing upside down.
    mirror: Option<(u32, u32)>,
}

impl Cpcl<'_> {
    fn line(&self, out: &mut Vec<u8>, text: &str) -> Result<(), AgentError> {
        out.extend_from_slice(&self.text.encode(text)?);
        out.extend_from_slice(b"\r\n");
        Ok(())
    }
}

impl Dialect for Cpcl<'_> {
    fn begin(&mut self, out: &mut Vec<u8>, geometry: &Geometry) -> Result<(), AgentError> {
        let Geometry {
            dpi,
            width_dots,
            height_dots,
            copies,
            ..
        } = geometry;
        let _ = write!(
            out,
            "! 0 {dpi} {dpi} {height_dots} {copies}\r\nPAGE-WIDTH {width_dots}\r\n"
        );
        settings(out, PrintSettings::of(geometry));
        self.mirror = geometry.rotate180.then_some((*width_dots, *height_dots));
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
        if self.magnification != Some(multiplier) {
            let _ = write!(out, "SETMAG {multiplier} {multiplier}\r\n");
            self.magnification = Some(multiplier);
        }
        match self.mirror {
            // Turned about its anchor, the row covers the mirrored box.
            Some((width, height)) => {
                let _ = write!(
                    out,
                    "TEXT180 24 0 {} {} ",
                    width.saturating_sub(x),
                    height.saturating_sub(y)
                );
            }
            None => {
                let _ = write!(out, "TEXT 24 0 {x} {y} ");
            }
        }
        self.line(out, row)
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
        if let Some((width, height)) = self.mirror {
            // Start, data, checksum (11 modules each) and stop (13 modules).
            let bars = (11 * value.len() as u32 + 35) * narrow;
            let left = width.saturating_sub(x + bars);
            let top = height.saturating_sub(y + bar_height);
            let _ = write!(out, "BARCODE 128 {narrow} 1 {bar_height} {left} {top} ");
            self.line(out, value)?;
            // Centred above the bars, upside down.
            let anchor = left + (bars + BARCODE_TEXT_DOTS * value.len() as u32) / 2;
            let _ = write!(out, "TEXT180 7 0 {anchor} {top} ");
            return self.line(out, value);
        }
        let _ = write!(
            out,
            "BARCODE-TEXT 7 0 0\r\nBARCODE 128 {narrow} 1 {bar_height} {x} {y} "
        );
        self.line(out, value)?;
        out.extend_from_slice(b"BARCODE-TEXT OFF\r\n");
        Ok(())
    }

    fn qr(
        &mut self,
        out: &mut Vec<u8>,
        x: u32,
        y: u32,
        cell: u32,
        side: u32,
        value: &str,
    ) -> Result<(), AgentError> {
        let (x, y) = match self.mirror {
            Some((width, height)) => (
                width.saturating_sub(x + side),
                height.saturating_sub(y + side),
            ),
            None => (x, y),
        };
        // Model 2, error correction M, automatic input mode.
        let _ = write!(out, "BARCODE QR {x} {y} M 2 U {cell}\r\nMA,");
        self.line(out, value)?;
        out.extend_from_slice(b"ENDQR\r\n");
        Ok(())
    }

    fn end(&mut self, out: &mut Vec<u8>, _geometry: &Geometry) -> Result<(), AgentError> {
        if self.magnification.is_some() {
            out.extend_from_slice(b"SETMAG 0 0\r\n");
        }
        out.extend_from_slice(b"FORM\r\nPRINT\r\n");
        Ok(())
    }
}

/// Appends one label printing `bitmap` `copies` times; returns where the
/// count digits are. `form` feeds to the next label (media with a height).
pub(super) fn bitmap_page(
    out: &mut Vec<u8>,
    bitmap: &Bitmap,
    dpi: u16,
    form: bool,
    print: PrintSettings,
    copies: u16,
) -> Range<usize> {
    let _ = write!(out, "! 0 {dpi} {dpi} {} ", bitmap.height);
    let start = out.len();
    let _ = write!(out, "{copies}");
    let count = start..out.len();
    let _ = write!(out, "\r\nPAGE-WIDTH {}\r\n", bitmap.width);
    settings(out, print);
    let _ = write!(out, "EG {} {} 0 0 ", bitmap.stride, bitmap.height);
    out.reserve(bitmap.bits.len() * 2 + 16);
    for byte in &bitmap.bits {
        out.push(HEX[usize::from(byte >> 4)]);
        out.push(HEX[usize::from(byte & 0x0F)]);
    }
    out.extend_from_slice(b"\r\n");
    if form {
        out.extend_from_slice(b"FORM\r\n");
    }
    out.extend_from_slice(b"PRINT\r\n");
    count
}

#[cfg(test)]
mod tests {
    use super::super::{PrintSettings, encode_label};
    use super::bitmap_page;
    use crate::model::{
        Barcode, BarcodeKind, Calibration, CommandLanguage, LabelTemplate, PrinterProfile,
    };
    use crate::raster::Bitmap;

    fn profile() -> PrinterProfile {
        PrinterProfile {
            language: CommandLanguage::Cpcl,
            dpi: 203,
            encoding: "gbk".to_owned(),
            media: None,
            calibration: Default::default(),
        }
    }

    #[test]
    fn label_with_title_barcode_and_chinese_text() {
        let template = LabelTemplate {
            width_mm: 60.0,
            height_mm: 40.0,
            gap_mm: 3.0,
            title: Some("Hi".to_owned()),
            barcode: Some(Barcode {
                value: "SF123".to_owned(),
                kind: BarcodeKind::Code128,
            }),
            lines: vec!["收件人".to_owned()],
        };
        let mut expected = b"! 0 203 203 320 3\r\n\
              PAGE-WIDTH 480\r\n\
              SETMAG 2 2\r\n\
              TEXT 24 0 24 24 Hi\r\n\
              BARCODE-TEXT 7 0 0\r\n\
              BARCODE 128 2 1 96 24 88 SF123\r\n\
              BARCODE-TEXT OFF\r\n\
              SETMAG 1 1\r\n\
              TEXT 24 0 24 224 "
            .to_vec();
        expected.extend_from_slice(&[0xCA, 0xD5, 0xBC, 0xFE, 0xC8, 0xCB]);
        expected.extend_from_slice(b"\r\nSETMAG 0 0\r\nFORM\r\nPRINT\r\n");
        assert_eq!(encode_label(&template, 3, &profile()).unwrap(), expected);
    }

    #[test]
    fn qr_label() {
        let template = LabelTemplate {
            width_mm: 60.0,
            height_mm: 40.0,
            gap_mm: 3.0,
            title: None,
            barcode: Some(Barcode {
                value: "a b".to_owned(),
                kind: BarcodeKind::Qrcode,
            }),
            lines: Vec::new(),
        };
        assert_eq!(
            String::from_utf8(encode_label(&template, 1, &profile()).unwrap()).unwrap(),
            "! 0 203 203 320 1\r\nPAGE-WIDTH 480\r\n\
             BARCODE QR 24 24 M 2 U 4\r\nMA,a b\r\nENDQR\r\n\
             FORM\r\nPRINT\r\n"
        );
    }

    #[test]
    fn bitmap_pages() {
        let bitmap = Bitmap {
            width: 12,
            height: 2,
            stride: 2,
            bits: vec![0xF0, 0x10, 0x0A, 0xB0],
        };
        let mut out = Vec::new();
        bitmap_page(&mut out, &bitmap, 300, true, PrintSettings::default(), 2);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "! 0 300 300 2 2\r\nPAGE-WIDTH 12\r\nEG 2 2 0 0 F0100AB0\r\nFORM\r\nPRINT\r\n"
        );
        let mut out = Vec::new();
        bitmap_page(&mut out, &bitmap, 203, false, PrintSettings::default(), 1);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "! 0 203 203 2 1\r\nPAGE-WIDTH 12\r\nEG 2 2 0 0 F0100AB0\r\nPRINT\r\n"
        );
        let mut out = Vec::new();
        let settings = PrintSettings {
            darkness: Some(15),
            speed: Some(2),
        };
        bitmap_page(&mut out, &bitmap, 203, false, settings, 1);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "! 0 203 203 2 1\r\nPAGE-WIDTH 12\r\nTONE 175\r\nSPEED 1\r\nEG 2 2 0 0 F0100AB0\r\nPRINT\r\n"
        );
    }

    #[test]
    fn upside_down_labels_mirror_every_element() {
        let template = LabelTemplate {
            width_mm: 60.0,
            height_mm: 40.0,
            gap_mm: 3.0,
            title: Some("Hi".to_owned()),
            barcode: Some(Barcode {
                value: "SF123".to_owned(),
                kind: BarcodeKind::Code128,
            }),
            lines: vec!["收件人".to_owned()],
        };
        let calibrated = PrinterProfile {
            calibration: Calibration {
                // 1 mm = 8 dots at 203 dpi.
                offset_x_mm: 1.0,
                rotate180: true,
                darkness: Some(3),
                speed: Some(9),
                ..Calibration::default()
            },
            ..profile()
        };
        // On a 480 x 320 dot label: the title row at (32, 24) turns about
        // (448, 296); the 180-dot wide bars at (32, 88), 96 high, land at
        // (268, 136) with their text centred above them.
        let mut expected = b"! 0 203 203 320 1\r\n\
              PAGE-WIDTH 480\r\n\
              TONE -60\r\n\
              SPEED 5\r\n\
              SETMAG 2 2\r\n\
              TEXT180 24 0 448 296 Hi\r\n\
              BARCODE 128 2 1 96 268 136 SF123\r\n\
              TEXT180 7 0 388 136 SF123\r\n\
              SETMAG 1 1\r\n\
              TEXT180 24 0 448 96 "
            .to_vec();
        expected.extend_from_slice(&[0xCA, 0xD5, 0xBC, 0xFE, 0xC8, 0xCB]);
        expected.extend_from_slice(b"\r\nSETMAG 0 0\r\nFORM\r\nPRINT\r\n");
        assert_eq!(encode_label(&template, 1, &calibrated).unwrap(), expected);

        let qr = LabelTemplate {
            title: None,
            barcode: Some(Barcode {
                value: "a b".to_owned(),
                kind: BarcodeKind::Qrcode,
            }),
            lines: Vec::new(),
            ..template
        };
        // Version 1 at 4 dots per module: 84 dots at (32, 24) -> (364, 212).
        let text = String::from_utf8(encode_label(&qr, 1, &calibrated).unwrap()).unwrap();
        assert!(text.contains("BARCODE QR 364 212 M 2 U 4\r\n"), "{text}");
    }
}

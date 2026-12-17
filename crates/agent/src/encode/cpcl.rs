//! CPCL commands for [`LabelTemplate`]s and 1-bit pages.
//!
//! Labels (CRLF line endings, text in the profile encoding):
//!
//! ```text
//! ! 0 <dpi> <dpi> <height dots> <copies>
//! PAGE-WIDTH <width dots>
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
//! Pages: `! 0 <dpi> <dpi> <h> <copies>`, `PAGE-WIDTH <w>`,
//! `EG <width bytes> <h> 0 0 <hex>` (`1` = black), `FORM` for labels with a
//! height (omitted for continuous media), `PRINT`.

use std::io::Write as _;
use std::ops::Range;

use super::TextEncoding;
use super::label::{Dialect, Geometry};
use crate::error::AgentError;
use crate::model::LabelTemplate;
use crate::raster::Bitmap;

const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// Renders `label` as CPCL commands in the profile encoding.
pub(super) fn render(
    label: &LabelTemplate,
    copies: u16,
    dpi: u16,
    text: TextEncoding<'_>,
) -> Result<Vec<u8>, AgentError> {
    let mut dialect = Cpcl {
        text,
        magnification: None,
    };
    super::label::render(label, copies, dpi, text, &mut dialect)
}

struct Cpcl<'a> {
    text: TextEncoding<'a>,
    magnification: Option<u32>,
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
        let _ = write!(out, "TEXT 24 0 {x} {y} ");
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
        _side: u32,
        value: &str,
    ) -> Result<(), AgentError> {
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
    copies: u16,
) -> Range<usize> {
    let _ = write!(out, "! 0 {dpi} {dpi} {} ", bitmap.height);
    let start = out.len();
    let _ = write!(out, "{copies}");
    let count = start..out.len();
    let _ = write!(
        out,
        "\r\nPAGE-WIDTH {}\r\nEG {} {} 0 0 ",
        bitmap.width, bitmap.stride, bitmap.height
    );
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
    use super::super::encode_label;
    use super::bitmap_page;
    use crate::model::{Barcode, BarcodeKind, CommandLanguage, LabelTemplate, PrinterProfile};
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
        bitmap_page(&mut out, &bitmap, 300, true, 2);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "! 0 300 300 2 2\r\nPAGE-WIDTH 12\r\nEG 2 2 0 0 F0100AB0\r\nFORM\r\nPRINT\r\n"
        );
        let mut out = Vec::new();
        bitmap_page(&mut out, &bitmap, 203, false, 1);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "! 0 203 203 2 1\r\nPAGE-WIDTH 12\r\nEG 2 2 0 0 F0100AB0\r\nPRINT\r\n"
        );
    }
}

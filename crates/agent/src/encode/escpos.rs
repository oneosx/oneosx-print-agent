//! ESC/POS commands for [`LabelTemplate`]s and 1-bit pages.
//!
//! ESC/POS has no page coordinates in standard mode, so a label is printed
//! top to bottom: the paper is fed to each element's top with `ESC J`, text
//! rows end with `LF` after `ESC 3` set the line spacing to the glyph
//! height, and the left margin is set with `GS L`. Motion units are assumed
//! to be one dot (the default of 203 and 300 dpi receipt printers). After
//! the content the paper is fed to the label height and partially cut
//! (`GS V 66 0`); copies repeat the whole label.
//!
//! - Text: `GS ! n` scales the 12 x 24 / 24 x 24 font A by the multiplier.
//!   Profiles encoded in GBK or GB18030 select the Chinese character mode
//!   (`FS &`), in which Chinese printers print GBK with built-in fonts.
//! - Code128: `GS h`, `GS w` (2..=6), human readable text below (`GS H 2`,
//!   `GS f 0`), `GS k 73` with code set B (`{B`, `{` written as `{{`).
//! - QR: `GS ( k` model 2, module size, error correction M, store, print.
//!
//! Pages: `ESC @`, then each page as `GS v 0` raster bands of at most 256
//! rows (`1` = black), `ESC d 3` and `GS V 66 0`; copies repeat the pages.
//! `GS V 66` feeds the last printed row past the cutter before cutting, so
//! nothing printed stays behind the cutter.
//!
//! Calibration: offsets are added to every element (see
//! [`super::encode_label`]); the left margin carries the horizontal offset
//! and the feed the vertical one. Upside-down labels switch on `ESC { 1`
//! (cleared by the `ESC @` of the next job), which turns each line in
//! place, and send the elements bottom first, each at the mirrored height,
//! so the label reads correctly when turned. Barcodes and QR codes turn as
//! far as the printer applies upside-down mode to them. ESC/POS has no
//! portable darkness or speed command: both are ignored.

use super::TextEncoding;
use super::label::{Dialect, GLYPH_DOTS, Geometry};
use crate::error::AgentError;
use crate::model::{Calibration, LabelTemplate};
use crate::raster::Bitmap;

const ESC: u8 = 0x1B;
const FS: u8 = 0x1C;
const GS: u8 = 0x1D;
const LF: u8 = 0x0A;

/// Rows per `GS v 0` band.
const BAND_ROWS: usize = 256;
/// Height of the human readable text below a barcode (font A).
const HRI_DOTS: u32 = GLYPH_DOTS;
/// `GS V 66 0`: feed to the cutter and cut partially.
const PARTIAL_CUT: [u8; 4] = [GS, b'V', 66, 0];

/// Renders `label` as ESC/POS commands in the profile encoding.
pub(super) fn render(
    label: &LabelTemplate,
    copies: u16,
    dpi: u16,
    calibration: &Calibration,
    text: TextEncoding<'_>,
) -> Result<Vec<u8>, AgentError> {
    let mut dialect = EscPos {
        text,
        position: 0,
        left: None,
        line_spacing: None,
        size: None,
        upside_down: calibration.rotate180.then(Vec::new),
    };
    super::label::render(label, copies, dpi, calibration, text, &mut dialect)
}

struct EscPos<'a> {
    text: TextEncoding<'a>,
    /// Dots fed since the top of the label.
    position: u32,
    left: Option<u32>,
    line_spacing: Option<u32>,
    size: Option<u8>,
    /// Elements of an upside-down label, written in reverse by `end`.
    upside_down: Option<Vec<Element>>,
}

/// One label element with its encoded data, top-left at (`x`, `y`).
struct Element {
    x: u32,
    y: u32,
    kind: Kind,
}

enum Kind {
    Text {
        multiplier: u32,
        data: Vec<u8>,
    },
    Code128 {
        bar_height: u32,
        narrow: u32,
        data: Vec<u8>,
    },
    Qr {
        cell: u32,
        side: u32,
        data: Vec<u8>,
    },
}

impl Element {
    fn bottom(&self) -> u32 {
        self.y
            + match &self.kind {
                Kind::Text { multiplier, .. } => GLYPH_DOTS * multiplier,
                Kind::Code128 { bar_height, .. } => bar_height + HRI_DOTS,
                Kind::Qr { side, .. } => *side,
            }
    }
}

impl EscPos<'_> {
    /// Writes `element` now, or keeps it for `end` on upside-down labels.
    fn place(&mut self, out: &mut Vec<u8>, element: Element) {
        match &mut self.upside_down {
            Some(elements) => elements.push(element),
            None => self.write(out, &element),
        }
    }

    fn write(&mut self, out: &mut Vec<u8>, element: &Element) {
        let Element { x, y, kind } = element;
        self.move_to(out, *x, *y);
        match kind {
            Kind::Text { multiplier, data } => {
                // Width and height magnification share the multiplier (1..=8).
                let factor = ((*multiplier).clamp(1, 8) - 1) as u8;
                let size = factor << 4 | factor;
                if self.size != Some(size) {
                    out.extend_from_slice(&[GS, b'!', size]);
                    self.size = Some(size);
                }
                let height = GLYPH_DOTS * multiplier;
                if self.line_spacing != Some(height) {
                    out.extend_from_slice(&[ESC, b'3', height.min(255) as u8]);
                    self.line_spacing = Some(height);
                }
                out.extend_from_slice(data);
                out.push(LF);
            }
            Kind::Code128 {
                bar_height,
                narrow,
                data,
            } => {
                // Bounded by `Dialect` limits and the 64 character value limit.
                out.extend_from_slice(&[
                    GS,
                    b'h',
                    *bar_height as u8,
                    GS,
                    b'w',
                    *narrow as u8,
                    GS,
                    b'H',
                    2,
                    GS,
                    b'f',
                    0,
                    GS,
                    b'k',
                    73,
                    data.len() as u8,
                ]);
                out.extend_from_slice(data);
            }
            Kind::Qr { cell, data, .. } => {
                // At most 500 characters of at most 4 bytes: fits the u16 length.
                let stored = u16_le((data.len() + 3) as u32);
                out.extend_from_slice(&[GS, b'(', b'k', 4, 0, 49, 65, 50, 0]);
                out.extend_from_slice(&[GS, b'(', b'k', 3, 0, 49, 67, *cell as u8]);
                out.extend_from_slice(&[GS, b'(', b'k', 3, 0, 49, 69, 49]);
                out.extend_from_slice(&[GS, b'(', b'k', stored[0], stored[1], 49, 80, 48]);
                out.extend_from_slice(data);
                out.extend_from_slice(&[GS, b'(', b'k', 3, 0, 49, 81, 48]);
            }
        }
        self.position = element.bottom();
    }

    /// Feeds the paper to dot row `y` and moves the left margin to `x`.
    fn move_to(&mut self, out: &mut Vec<u8>, x: u32, y: u32) {
        while self.position < y {
            let step = (y - self.position).min(255);
            out.extend_from_slice(&[ESC, b'J', step as u8]);
            self.position += step;
        }
        if self.left != Some(x) {
            out.extend_from_slice(&[GS, b'L']);
            out.extend_from_slice(&u16_le(x));
            self.left = Some(x);
        }
    }
}

impl Dialect for EscPos<'_> {
    const MIN_NARROW: u32 = 2;
    const MAX_NARROW: u32 = 6;
    const MAX_BAR_HEIGHT: u32 = 255;
    const MAX_QR_CELL: u32 = 16;

    fn begin(&mut self, out: &mut Vec<u8>, _geometry: &Geometry) -> Result<(), AgentError> {
        out.extend_from_slice(&[ESC, b'@']);
        if self.text.is_gbk() {
            out.extend_from_slice(&[FS, b'&']);
        }
        if self.upside_down.is_some() {
            out.extend_from_slice(&[ESC, b'{', 1]);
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
        let data = self.text.encode(row)?;
        let kind = Kind::Text { multiplier, data };
        self.place(out, Element { x, y, kind });
        Ok(())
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
        let mut data = Vec::with_capacity(value.len() + 4);
        data.extend_from_slice(b"{B");
        for byte in value.bytes() {
            if byte == b'{' {
                data.push(b'{');
            }
            data.push(byte);
        }
        let kind = Kind::Code128 {
            bar_height,
            narrow,
            data,
        };
        self.place(out, Element { x, y, kind });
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
        let data = self.text.encode(value)?;
        let kind = Kind::Qr { cell, side, data };
        self.place(out, Element { x, y, kind });
        Ok(())
    }

    fn end(&mut self, out: &mut Vec<u8>, geometry: &Geometry) -> Result<(), AgentError> {
        // Offsets may push content past the label height; the label grows.
        let mut height = geometry.height_dots;
        if let Some(elements) = self.upside_down.take() {
            height = elements.iter().map(Element::bottom).fold(height, u32::max);
            for mut element in elements.into_iter().rev() {
                // Mirrored: the bottom edge becomes the top one.
                element.y = height - element.bottom();
                self.write(out, &element);
            }
        }
        let left = self.left.unwrap_or(0);
        self.move_to(out, left, height);
        out.extend_from_slice(&PARTIAL_CUT);
        let label = out.len();
        for _ in 1..geometry.copies {
            out.extend_from_within(..label);
        }
        Ok(())
    }
}

/// Starts a job of bitmap pages.
pub(super) fn begin_bitmap_job(out: &mut Vec<u8>) {
    out.extend_from_slice(&[ESC, b'@']);
}

/// Appends `bitmap` as raster bands, a feed and a partial cut.
pub(super) fn bitmap_page(out: &mut Vec<u8>, bitmap: &Bitmap) {
    if bitmap.stride > 0 {
        // Strides above 65535 bytes (524280 dots) cannot occur: pages are
        // at most 300 mm wide.
        let width = u16_le(bitmap.stride as u32);
        for band in bitmap.bits.chunks(BAND_ROWS * bitmap.stride) {
            let rows = u16_le((band.len() / bitmap.stride) as u32);
            out.extend_from_slice(&[GS, b'v', b'0', 0, width[0], width[1], rows[0], rows[1]]);
            out.extend_from_slice(band);
        }
    }
    out.extend_from_slice(&[ESC, b'd', 3]);
    out.extend_from_slice(&PARTIAL_CUT);
}

fn u16_le(value: u32) -> [u8; 2] {
    [(value & 0xFF) as u8, (value >> 8 & 0xFF) as u8]
}

#[cfg(test)]
mod tests {
    use super::super::encode_label;
    use super::{begin_bitmap_job, bitmap_page};
    use crate::error::ErrorCode;
    use crate::model::{
        Barcode, BarcodeKind, Calibration, CommandLanguage, LabelTemplate, PrinterProfile,
    };
    use crate::raster::Bitmap;

    fn profile(encoding: &str) -> PrinterProfile {
        PrinterProfile {
            language: CommandLanguage::Escpos,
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

    #[test]
    fn label_feeds_to_each_element_and_cuts() {
        let mut template = label();
        template.height_mm = 50.0;
        template.title = Some("Hi".to_owned());
        template.barcode = Some(Barcode {
            value: "A{1".to_owned(),
            kind: BarcodeKind::Code128,
        });
        template.lines = vec!["收件人".to_owned(), String::new(), "ok".to_owned()];
        let bytes = encode_label(&template, 2, &profile("gbk")).unwrap();

        let mut one = vec![0x1B, b'@', 0x1C, b'&'];
        // Title at y 24, x 24, double size, 48-dot rows.
        one.extend_from_slice(&[0x1B, b'J', 24, 0x1D, b'L', 24, 0]);
        one.extend_from_slice(&[0x1D, b'!', 0x11, 0x1B, b'3', 48]);
        one.extend_from_slice(b"Hi\n");
        // Barcode at 88: fed 16 from 72; 96-dot bars, 2-dot modules.
        one.extend_from_slice(&[0x1B, b'J', 16]);
        one.extend_from_slice(&[
            0x1D, b'h', 96, 0x1D, b'w', 2, 0x1D, b'H', 2, 0x1D, b'f', 0, 0x1D, b'k', 73, 6,
        ]);
        one.extend_from_slice(b"{BA{{1");
        // Barcode reserved to 208, body at 224; the printer is at 88 + 96 + 24.
        one.extend_from_slice(&[0x1B, b'J', 16]);
        one.extend_from_slice(&[0x1D, b'!', 0x00, 0x1B, b'3', 24]);
        one.extend_from_slice(&[0xCA, 0xD5, 0xBC, 0xFE, 0xC8, 0xCB, b'\n']);
        // Blank line: rows are 30 dots apart, so "ok" starts at 284.
        one.extend_from_slice(&[0x1B, b'J', 36]);
        one.extend_from_slice(b"ok\n");
        // Feed from 308 to the 400-dot label height, then cut.
        one.extend_from_slice(&[0x1B, b'J', 92, 0x1D, b'V', 66, 0]);

        let mut expected = one.clone();
        expected.extend_from_slice(&one);
        assert_eq!(bytes, expected);
    }

    #[test]
    fn qr_label() {
        let mut template = label();
        template.barcode = Some(Barcode {
            value: "abc".to_owned(),
            kind: BarcodeKind::Qrcode,
        });
        let bytes = encode_label(&template, 1, &profile("utf-8")).unwrap();
        let mut expected = vec![0x1B, b'@'];
        expected.extend_from_slice(&[0x1B, b'J', 24, 0x1D, b'L', 24, 0]);
        expected.extend_from_slice(&[0x1D, b'(', b'k', 4, 0, 49, 65, 50, 0]);
        expected.extend_from_slice(&[0x1D, b'(', b'k', 3, 0, 49, 67, 4]);
        expected.extend_from_slice(&[0x1D, b'(', b'k', 3, 0, 49, 69, 49]);
        expected.extend_from_slice(&[0x1D, b'(', b'k', 6, 0, 49, 80, 48, b'a', b'b', b'c']);
        expected.extend_from_slice(&[0x1D, b'(', b'k', 3, 0, 49, 81, 48]);
        // Version 1 at 4 dots: 84 dots, printer at 108; feed 212 to 320.
        expected.extend_from_slice(&[0x1B, b'J', 212, 0x1D, b'V', 66, 0]);
        assert_eq!(bytes, expected);
    }

    #[test]
    fn upside_down_labels_print_bottom_first() {
        let mut template = label();
        template.title = Some("Hi".to_owned());
        template.lines = vec!["ok".to_owned()];
        let calibrated = PrinterProfile {
            calibration: Calibration {
                // 1 mm = 8 dots at 203 dpi; darkness and speed are ignored.
                offset_y_mm: 1.0,
                rotate180: true,
                darkness: Some(10),
                speed: Some(3),
                ..Calibration::default()
            },
            ..profile("gbk")
        };
        let bytes = encode_label(&template, 1, &calibrated).unwrap();
        // Laid out: "Hi" 32..80, "ok" 96..120 on a 320-dot label. Mirrored:
        // "ok" at 200, then "Hi" at 240, then the feed to 320.
        let mut expected = vec![0x1B, b'@', 0x1C, b'&', 0x1B, b'{', 1];
        expected.extend_from_slice(&[0x1B, b'J', 200, 0x1D, b'L', 24, 0]);
        expected.extend_from_slice(&[0x1D, b'!', 0x00, 0x1B, b'3', 24]);
        expected.extend_from_slice(b"ok\n");
        expected.extend_from_slice(&[0x1B, b'J', 16]);
        expected.extend_from_slice(&[0x1D, b'!', 0x11, 0x1B, b'3', 48]);
        expected.extend_from_slice(b"Hi\n");
        expected.extend_from_slice(&[0x1B, b'J', 32, 0x1D, b'V', 66, 0]);
        assert_eq!(bytes, expected);
    }

    #[test]
    fn long_feeds_are_split() {
        let mut template = label();
        template.height_mm = 100.0;
        template.lines = vec!["x".to_owned()];
        let bytes = encode_label(&template, 1, &profile("gbk")).unwrap();
        // 100 mm = 799 dots; the line ends at 48: 751 = 255 + 255 + 241.
        assert!(bytes.ends_with(&[
            b'x', b'\n', 0x1B, b'J', 255, 0x1B, b'J', 255, 0x1B, b'J', 241, 0x1D, b'V', 66, 0
        ]));
    }

    #[test]
    fn code128_needs_two_dot_modules() {
        // 36 characters need 431 modules: 862 dots exceed the 432 printable.
        let mut template = label();
        template.barcode = Some(Barcode {
            value: "A".repeat(36),
            kind: BarcodeKind::Code128,
        });
        assert_eq!(
            encode_label(&template, 1, &profile("gbk"))
                .unwrap_err()
                .code,
            ErrorCode::LabelOverflow
        );
    }

    #[test]
    fn bitmap_pages_use_bands_of_256_rows() {
        let bitmap = Bitmap {
            width: 9,
            height: 300,
            stride: 2,
            bits: (0..600).map(|i| (i % 251) as u8).collect(),
        };
        let mut out = Vec::new();
        begin_bitmap_job(&mut out);
        bitmap_page(&mut out, &bitmap);
        let mut expected = vec![0x1B, b'@', 0x1D, b'v', b'0', 0, 2, 0, 0, 1];
        expected.extend_from_slice(&bitmap.bits[..512]);
        expected.extend_from_slice(&[0x1D, b'v', b'0', 0, 2, 0, 44, 0]);
        expected.extend_from_slice(&bitmap.bits[512..]);
        expected.extend_from_slice(&[0x1B, b'd', 3, 0x1D, b'V', 66, 0]);
        assert_eq!(out, expected);
    }
}

//! Turns job content into the bytes a printer receives.
//!
//! - [`encode_text`] converts text to bytes in an explicit encoding.
//! - [`encode_label`] renders a [`LabelTemplate`] into printer commands. The
//!   layout rules are documented on [`encode_label`]; each language module
//!   (`tspl`, `zpl`, `escpos`, `cpcl`) documents its commands.
//! - [`BitmapJob`] encodes 1-bit pages for printers fed with commands.
//!
//! The profile's [`Calibration`] applies to both. Native labels: offsets
//! move every element (in dots, relative to the content as it is read),
//! scale is not applied (fonts and barcode modules come in whole dots), and
//! the rest maps to commands:
//!
//! | | TSPL | ZPL | CPCL | ESC/POS |
//! | --- | --- | --- | --- | --- |
//! | rotate180 | `DIRECTION 0` (else `1`) | `^POI`, then `^XA^PON^XZ` | elements mirrored, text `T180` | `ESC { 1` |
//! | darkness d | `DENSITY d` | `~SD{2d}` | `TONE`, see `cpcl` | ignored |
//! | speed s | `SPEED s` | `^PR{s}` | `SPEED min(s,6)-1` | ignored |
//!
//! Bitmap pages arrive already scaled, shifted and turned by `raster`;
//! only darkness and speed are written, as above.

mod cpcl;
mod escpos;
mod label;
mod tspl;
mod zpl;

use std::ops::Range;

use encoding_rs::{EncoderResult, Encoding, GB18030, GBK, REPLACEMENT, UTF_8, UTF_16BE, UTF_16LE};

use crate::error::{AgentError, ErrorCode};
use crate::model::{Calibration, CommandLanguage, LabelTemplate, Media, PrinterProfile};
use crate::raster::Bitmap;

/// Upper bound of the commands produced for one document job.
const MAX_JOB_BYTES: usize = 512 << 20;

/// Encodes `text` with the WHATWG encoding `label` (e.g. `gbk`).
///
/// Labels are matched like browsers do (case-insensitive, surrounding
/// whitespace ignored, aliases such as `gb2312` accepted). UTF-8 passes
/// through unchanged; UTF-16LE/BE are written without a byte order mark.
///
/// Errors: `unknown_encoding` for an unknown label (or a label that only
/// exists for decoding, such as `iso-2022-kr`), `unencodable_text` when a
/// character has no representation in the encoding; the message names the
/// first such character. Never substitutes.
pub fn encode_text(text: &str, label: &str) -> Result<Vec<u8>, AgentError> {
    let encoding = resolve_encoding(label)?;
    encode_with(text, encoding, label)
}

/// Renders a label template into the printer's command language.
///
/// `copies` is 1..=100. Errors: `unsupported_language` for profiles without
/// a command language, `invalid_label`, `label_overflow`, `invalid_barcode`,
/// `unknown_encoding`, `unencodable_text`.
///
/// Validation:
/// - width 10..=200 mm, height 10..=400 mm, gap 0..=20 mm; sizes are rounded
///   to 0.1 mm;
/// - title at most 200 characters, at most 50 lines of at most 500
///   characters each; at least one of title, barcode or a non-blank line;
/// - Code128 values are 1..=64 printable ASCII characters, QR values 1..=500
///   characters;
/// - the profile dpi is 100..=600 and its encoding must be ASCII compatible.
///
/// Layout (all distances derive from millimetres and the profile dpi, with
/// dots = round(mm × dpi / 25.4)), identical in every language:
/// - 3 mm margin on every side; elements are left aligned at the margin and
///   stacked top to bottom: title, barcode, body lines, 2 mm apart;
/// - text is measured in a 24-dot font: at multiplier 1 a glyph is 24 dots
///   high, ASCII characters are 12 dots wide and every other character is
///   24 dots wide. Body text uses multiplier m = max(1, round(dpi / 203)),
///   the title 2m; lines within a block are spaced by a quarter of the glyph
///   height. TSPL prints with `TSS24.BF2`, ESC/POS with font A and CPCL with
///   font 24 (the GBK fonts of Chinese printers); ZPL uses the scalable font
///   0, which needs a printer with a CJK font for Chinese text;
/// - long title and body lines wrap greedily to the printable width,
///   preferring the last space before an ASCII word and otherwise breaking
///   between any two characters; blank body lines keep their vertical space;
/// - Code128 bars are 12 mm high (ESC/POS: at most 255 dots) with the human
///   readable text below (3 mm reserved), narrow bar max(1, round(0.25 mm))
///   (ESC/POS 2..=6, ZPL at most 10), shrunk to the narrowest the language
///   prints when the barcode would be wider than the printable width;
/// - QR codes use error correction M and a cell of max(2, round(0.5 mm))
///   (ZPL at most 10, ESC/POS at most 16);
/// - content that does not fit inside the margins fails with
///   `label_overflow`; nothing is silently dropped or clipped.
///
/// String literals never carry control characters (they become spaces) or
/// surrounding whitespace; each language escapes its own delimiters.
///
/// The profile's calibration applies: offsets shift every element,
/// `rotate180`, darkness and speed map to the language's commands (see the
/// module docs); the scale percentages do not apply to native labels.
pub fn encode_label(
    label: &LabelTemplate,
    copies: u16,
    profile: &PrinterProfile,
) -> Result<Vec<u8>, AgentError> {
    let render = match profile.language {
        CommandLanguage::Tspl => tspl::render,
        CommandLanguage::Zpl => zpl::render,
        CommandLanguage::Escpos => escpos::render,
        CommandLanguage::Cpcl => cpcl::render,
        CommandLanguage::None => {
            return Err(AgentError::new(
                ErrorCode::UnsupportedLanguage,
                "label templates require a printer profile with a command language",
            ));
        }
    };
    let encoding = resolve_encoding(&profile.encoding)?;
    if !encoding.is_ascii_compatible() {
        return Err(AgentError::new(
            ErrorCode::UnknownEncoding,
            format!(
                "encoding `{}` cannot carry printer commands; use an ASCII compatible encoding such as gbk",
                profile.encoding
            ),
        ));
    }
    let text = TextEncoding {
        encoding,
        label: &profile.encoding,
    };
    render(label, copies, profile.dpi, &profile.calibration, text)
}

/// Darkness and speed from the calibration, written by each language in
/// its job or page header. `None` keeps the printer's own setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PrintSettings {
    /// 0..=15.
    darkness: Option<u8>,
    /// Inches per second, 1..=14.
    speed: Option<u8>,
}

impl PrintSettings {
    fn from_calibration(calibration: &Calibration) -> Self {
        Self {
            darkness: calibration.darkness,
            speed: calibration.speed,
        }
    }

    fn of(geometry: &label::Geometry) -> Self {
        Self {
            darkness: geometry.darkness,
            speed: geometry.speed,
        }
    }
}

/// The profile's text encoding, for string literals in commands.
#[derive(Clone, Copy)]
struct TextEncoding<'a> {
    encoding: &'static Encoding,
    /// The profile's spelling, for error messages.
    label: &'a str,
}

impl TextEncoding<'_> {
    fn encode(&self, text: &str) -> Result<Vec<u8>, AgentError> {
        encode_with(text, self.encoding, self.label)
    }

    fn is_utf8(&self) -> bool {
        self.encoding == UTF_8
    }

    /// GBK or its superset GB18030, the encodings of Chinese built-in fonts.
    fn is_gbk(&self) -> bool {
        self.encoding == GBK || self.encoding == GB18030
    }
}

/// Encodes the 1-bit pages of a document job in a command language.
///
/// Copies are collated: a multi-page document is sent page 1..n once per
/// copy, each page printed once. A single page uses the printer's own count
/// where the language has one (`PRINT 1,n`, `^PQn`, the CPCL header);
/// ESC/POS has none and repeats the page.
///
/// Pages must already be placed on the media with the calibration's scale,
/// offsets and rotation (`raster`); the job adds its darkness and speed.
pub(crate) struct BitmapJob<'a> {
    language: CommandLanguage,
    dpi: u16,
    media: &'a Media,
    settings: PrintSettings,
    copies: u16,
    out: Vec<u8>,
    /// Where the first page starts; copies repeat from here.
    pages_start: usize,
    pages: u32,
    /// The print count digits of the first page, when the language has one.
    first_count: Option<Range<usize>>,
}

impl<'a> BitmapJob<'a> {
    /// Errors: `unsupported_language` for [`CommandLanguage::None`].
    pub(crate) fn new(
        language: CommandLanguage,
        dpi: u16,
        media: &'a Media,
        calibration: &Calibration,
        copies: u16,
    ) -> Result<Self, AgentError> {
        let mut out = Vec::new();
        match language {
            CommandLanguage::None => {
                return Err(AgentError::new(
                    ErrorCode::UnsupportedLanguage,
                    "documents for this printer need a profile with a command language",
                ));
            }
            CommandLanguage::Escpos => escpos::begin_bitmap_job(&mut out),
            CommandLanguage::Tspl | CommandLanguage::Zpl | CommandLanguage::Cpcl => {}
        }
        let pages_start = out.len();
        Ok(Self {
            language,
            dpi,
            media,
            settings: PrintSettings::from_calibration(calibration),
            copies,
            out,
            pages_start,
            pages: 0,
            first_count: None,
        })
    }

    /// Appends one page, printed once. Errors: `too_many_pages` when the
    /// job's commands would exceed 512 MiB.
    pub(crate) fn page(&mut self, bitmap: &Bitmap) -> Result<(), AgentError> {
        let out = &mut self.out;
        let settings = self.settings;
        let count = match self.language {
            CommandLanguage::Tspl => Some(tspl::bitmap_page(
                out, bitmap, self.media, self.dpi, settings, 1,
            )),
            CommandLanguage::Zpl => Some(zpl::bitmap_page(out, bitmap, settings, 1)),
            CommandLanguage::Cpcl => Some(cpcl::bitmap_page(
                out,
                bitmap,
                self.dpi,
                self.media.height_mm.is_some(),
                settings,
                1,
            )),
            CommandLanguage::Escpos => {
                escpos::bitmap_page(out, bitmap);
                None
            }
            // Refused by `new`.
            CommandLanguage::None => None,
        };
        if self.pages == 0 {
            self.first_count = count;
        }
        self.pages += 1;
        if self.final_len() > MAX_JOB_BYTES {
            return Err(AgentError::new(
                ErrorCode::TooManyPages,
                format!(
                    "the printer commands for this job would exceed {} MiB; print fewer pages or copies",
                    MAX_JOB_BYTES >> 20
                ),
            ));
        }
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Vec<u8> {
        if self.copies <= 1 {
            return self.out;
        }
        if self.pages == 1
            && let Some(count) = self.first_count.take()
        {
            self.out.splice(count, self.copies.to_string().into_bytes());
            return self.out;
        }
        let end = self.out.len();
        self.out.reserve(self.final_len() - end);
        for _ in 1..self.copies {
            self.out.extend_from_within(self.pages_start..end);
        }
        self.out
    }

    /// Length of the finished job.
    fn final_len(&self) -> usize {
        if self.pages == 1 && self.first_count.is_some() {
            // The count grows from "1" to at most "100".
            self.out.len() + 2
        } else {
            let pages = self.out.len() - self.pages_start;
            self.pages_start + pages * usize::from(self.copies.max(1))
        }
    }
}

/// Looks up an encoding that can be used for output.
fn resolve_encoding(label: &str) -> Result<&'static Encoding, AgentError> {
    match Encoding::for_label(label.as_bytes()) {
        Some(encoding) if encoding != REPLACEMENT => Ok(encoding),
        Some(_) => Err(AgentError::new(
            ErrorCode::UnknownEncoding,
            format!("encoding `{label}` can only be decoded, not used to encode text"),
        )),
        None => Err(AgentError::new(
            ErrorCode::UnknownEncoding,
            format!("unknown text encoding `{label}`"),
        )),
    }
}

/// Encodes without replacement. `label` is the caller's spelling, used in
/// error messages.
fn encode_with(
    text: &str,
    encoding: &'static Encoding,
    label: &str,
) -> Result<Vec<u8>, AgentError> {
    if encoding == UTF_8 {
        return Ok(text.as_bytes().to_vec());
    }
    // encoding_rs only encodes UTF-16 as UTF-8 (WHATWG output encoding), so
    // these are written here.
    if encoding == UTF_16LE {
        return Ok(text.encode_utf16().flat_map(u16::to_le_bytes).collect());
    }
    if encoding == UTF_16BE {
        return Ok(text.encode_utf16().flat_map(u16::to_be_bytes).collect());
    }

    let mut encoder = encoding.new_encoder();
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    loop {
        let (result, read) =
            encoder.encode_from_utf8_to_vec_without_replacement(rest, &mut out, true);
        rest = &rest[read..];
        match result {
            EncoderResult::InputEmpty => return Ok(out),
            // Room for the remaining input plus the longest escape sequence
            // a stateful encoding (ISO-2022-JP) may add.
            EncoderResult::OutputFull => out.reserve(rest.len() + 8),
            EncoderResult::Unmappable(c) => {
                return Err(AgentError::new(
                    ErrorCode::UnencodableText,
                    format!(
                        "character '{}' (U+{:04X}) cannot be encoded in {label}",
                        c.escape_debug(),
                        u32::from(c)
                    ),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_passes_through() {
        assert_eq!(
            encode_text("中文 a\r\n", "UTF-8").unwrap(),
            "中文 a\r\n".as_bytes()
        );
    }

    #[test]
    fn gbk_bytes() {
        // 中 = D6D0, 文 = CEC4 in GBK; aliases and case are accepted.
        let expected = [0xD6, 0xD0, 0xCE, 0xC4, b'A'];
        assert_eq!(encode_text("中文A", "gbk").unwrap(), expected);
        assert_eq!(encode_text("中文A", " GB2312 ").unwrap(), expected);
    }

    #[test]
    fn gb18030_encodes_characters_outside_gbk() {
        assert_eq!(
            encode_text("😀", "gb18030").unwrap(),
            [0x94, 0x39, 0xFC, 0x36]
        );
        assert_eq!(
            encode_text("😀", "gbk").unwrap_err().code,
            ErrorCode::UnencodableText
        );
    }

    #[test]
    fn utf16_is_encoded_not_substituted_with_utf8() {
        assert_eq!(
            encode_text("a中", "utf-16le").unwrap(),
            [0x61, 0x00, 0x2D, 0x4E]
        );
        assert_eq!(
            encode_text("a中", "utf-16be").unwrap(),
            [0x00, 0x61, 0x4E, 0x2D]
        );
    }

    #[test]
    fn long_input_grows_the_buffer() {
        // U+00C0 takes two UTF-8 bytes but four GB18030 bytes.
        let text = "À".repeat(1000);
        let bytes = encode_text(&text, "gb18030").unwrap();
        assert_eq!(bytes.len(), 4000);
        assert!(bytes.chunks(4).all(|c| c == &bytes[..4]));
    }

    #[test]
    fn unknown_encoding() {
        let err = encode_text("a", "klingon").unwrap_err();
        assert_eq!(err.code, ErrorCode::UnknownEncoding);
        assert!(err.message.contains("klingon"));
        // Decode-only label mapping to the replacement encoding.
        let err = encode_text("a", "iso-2022-kr").unwrap_err();
        assert_eq!(err.code, ErrorCode::UnknownEncoding);
    }

    #[test]
    fn unencodable_character_is_named_and_never_replaced() {
        let err = encode_text("ok 😀 and ☃", "gbk").unwrap_err();
        assert_eq!(err.code, ErrorCode::UnencodableText);
        assert!(err.message.contains("U+1F600"), "{}", err.message);
        assert!(!err.message.contains("U+2603"));
        let err = encode_text("x中", "windows-1252").unwrap_err();
        assert_eq!(err.code, ErrorCode::UnencodableText);
        assert!(err.message.contains("U+4E2D"));
    }
}

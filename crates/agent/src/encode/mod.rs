//! Turns job content into the bytes a printer receives.
//!
//! - [`encode_text`] converts text to bytes in an explicit encoding.
//! - [`encode_label`] renders a [`LabelTemplate`] into printer commands. The
//!   layout rules are documented on [`encode_label`] and in the `tspl`
//!   module.

mod tspl;

use encoding_rs::{EncoderResult, Encoding, REPLACEMENT, UTF_8, UTF_16BE, UTF_16LE};

use crate::error::{AgentError, ErrorCode};
use crate::model::{CommandLanguage, LabelTemplate, PrinterProfile};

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
/// `copies` is 1..=100. Errors: `unsupported_language` unless the profile is
/// TSPL (other languages arrive in M3), `invalid_label`, `label_overflow`,
/// `invalid_barcode`, `unknown_encoding`, `unencodable_text`.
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
/// dots = round(mm × dpi / 25.4)):
/// - 3 mm margin on every side; elements are left aligned at the margin and
///   stacked top to bottom: title, barcode, body lines, 2 mm apart;
/// - text uses the built-in `TSS24.BF2` font (GBK): at multiplier 1 a glyph
///   is 24 dots high, ASCII characters are 12 dots wide and every other
///   character is 24 dots wide. Body text uses multiplier
///   m = max(1, round(dpi / 203)), the title 2m; lines within a block are
///   spaced by a quarter of the glyph height;
/// - long title and body lines wrap greedily to the printable width,
///   preferring the last space before an ASCII word and otherwise breaking
///   between any two characters; blank body lines keep their vertical space;
/// - Code128 bars are 12 mm high with the human readable text below
///   (3 mm reserved), narrow bar max(1, round(0.25 mm)), shrunk to 1 dot when
///   the barcode would be wider than the printable width;
/// - QR codes use error correction M and a cell of max(2, round(0.5 mm));
/// - content that does not fit inside the margins fails with
///   `label_overflow`; nothing is silently dropped or clipped.
///
/// In command string literals `"` becomes `\["]`, control characters become
/// spaces and surrounding whitespace is trimmed.
pub fn encode_label(
    label: &LabelTemplate,
    copies: u16,
    profile: &PrinterProfile,
) -> Result<Vec<u8>, AgentError> {
    if profile.language != CommandLanguage::Tspl {
        return Err(AgentError::new(
            ErrorCode::UnsupportedLanguage,
            "label templates require a TSPL printer profile",
        ));
    }
    let encoding = resolve_encoding(&profile.encoding)?;
    if !encoding.is_ascii_compatible() {
        return Err(AgentError::new(
            ErrorCode::UnknownEncoding,
            format!(
                "encoding `{}` cannot carry TSPL commands; use an ASCII compatible encoding such as gbk",
                profile.encoding
            ),
        ));
    }
    let commands = tspl::render(label, copies, profile.dpi, |text| {
        encode_with(text, encoding, &profile.encoding)
    })?;
    encode_with(&commands, encoding, &profile.encoding)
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

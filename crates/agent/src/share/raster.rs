//! Decoders for the raster formats AirPrint and IPP Everywhere clients send:
//! PWG Raster (PWG 5102.4, `image/pwg-raster`) and Apple raster (URF,
//! `image/urf`). Pages are wrapped losslessly into a PDF whose page size is
//! the raster's size at its own resolution, so the normal document path
//! prints them at actual size (and applies the printer's calibration).
//!
//! Both formats compress lines the same way: a line-repeat byte, then runs
//! where a control byte 0..=127 repeats the next pixel `control + 1` times,
//! 129..=255 is followed by `257 - control` literal pixels and 128 fills the
//! rest of the line with white (as CUPS decodes it).

use std::io::Write as _;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use lopdf::{Document, Object, Stream, dictionary};

use crate::error::{AgentError, ErrorCode};

pub(crate) const PWG_SYNC: &[u8; 4] = b"RaS2";
pub(crate) const URF_MAGIC: &[u8; 8] = b"UNIRAST\0";
const PWG_HEADER_LEN: usize = 1796;
const URF_PAGE_HEADER_LEN: usize = 32;
/// Upper bound for one page, like the raster module's.
const MAX_PAGE_PIXELS: u64 = 200_000_000;
/// Upper bound for the decoded bytes of all pages of a job, which bounds
/// the time spent decompressing a small but highly compressed stream.
const MAX_DECODED_BYTES: u64 = 8 << 30;
const DPI_RANGE: std::ops::RangeInclusive<u32> = 36..=4800;

/// Pixel layouts the agent decodes (and advertises).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pixels {
    /// 1 bit per pixel, 1 = black (PWG `black_1`).
    Black1,
    /// 8-bit gray, 0 = black (PWG `sgray_8`, URF `W8`).
    Gray8,
    /// 8-bit RGB (PWG `srgb_8`, URF `SRGB24`).
    Rgb8,
}

impl Pixels {
    /// Bytes of one compression unit: a pixel, or a byte of 1-bit pixels.
    fn unit(self) -> usize {
        match self {
            Pixels::Black1 | Pixels::Gray8 => 1,
            Pixels::Rgb8 => 3,
        }
    }

    fn bytes_per_line(self, width: u32) -> u64 {
        let width = u64::from(width);
        match self {
            Pixels::Black1 => width.div_ceil(8),
            Pixels::Gray8 => width,
            Pixels::Rgb8 => width * 3,
        }
    }

    fn white(self) -> u8 {
        match self {
            Pixels::Black1 => 0x00,
            Pixels::Gray8 | Pixels::Rgb8 => 0xFF,
        }
    }
}

/// Geometry and layout of one page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageSpec {
    pub width: u32,
    pub height: u32,
    pub dpi_x: u32,
    pub dpi_y: u32,
    pub pixels: Pixels,
}

impl PageSpec {
    fn validate(self) -> Result<Self, AgentError> {
        if self.width == 0 || self.height == 0 {
            return Err(invalid("a raster page has no pixels"));
        }
        if u64::from(self.width) * u64::from(self.height) > MAX_PAGE_PIXELS {
            return Err(invalid(format!(
                "a raster page has {} x {} pixels; at most {} megapixels are supported",
                self.width,
                self.height,
                MAX_PAGE_PIXELS / 1_000_000
            )));
        }
        if !DPI_RANGE.contains(&self.dpi_x) || !DPI_RANGE.contains(&self.dpi_y) {
            return Err(invalid(format!(
                "a raster page has an unsupported resolution {} x {} dpi",
                self.dpi_x, self.dpi_y
            )));
        }
        Ok(self)
    }

    /// Physical size in millimetres.
    pub(crate) fn size_mm(&self) -> (f32, f32) {
        let mm = |pixels: u32, dpi: u32| (f64::from(pixels) * 25.4 / f64::from(dpi)) as f32;
        (mm(self.width, self.dpi_x), mm(self.height, self.dpi_y))
    }
}

/// A decoded raster document.
#[derive(Debug)]
pub(crate) struct RasterPdf {
    pub pdf: Vec<u8>,
    /// Size of the first page in millimetres.
    pub page_mm: (f32, f32),
}

fn invalid(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::InvalidDocument, message)
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8], AgentError> {
    let (head, rest) = input
        .split_at_checked(len)
        .ok_or_else(|| invalid("the raster data is truncated"))?;
    *input = rest;
    Ok(head)
}

fn be_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// Decodes a PWG Raster stream into a PDF.
/// Errors: `invalid_document`, `too_many_pages`, `payload_too_large`.
pub(crate) fn pwg_to_pdf(data: &[u8]) -> Result<RasterPdf, AgentError> {
    let mut input = data
        .strip_prefix(PWG_SYNC)
        .ok_or_else(|| invalid("PWG raster data must start with RaS2"))?;
    let mut writer = PdfWriter::new();
    while !input.is_empty() {
        let header = take(&mut input, PWG_HEADER_LEN)?;
        writer.page(pwg_page(header)?, &mut input)?;
    }
    writer.finish()
}

/// The page geometry from a 1796-byte PWG page header.
fn pwg_page(header: &[u8]) -> Result<PageSpec, AgentError> {
    if !header.starts_with(b"PwgRaster\0") {
        return Err(invalid("a PWG raster page header is malformed"));
    }
    let get = |offset| be_u32(header, offset);
    let (bits_per_color, bits_per_pixel, color_order, color_space) =
        (get(384), get(388), get(396), get(400));
    if color_order != 0 {
        return Err(invalid("PWG raster pages must use chunky pixels"));
    }
    let pixels = match (color_space, bits_per_color, bits_per_pixel) {
        // black
        (3, 1, 1) => Pixels::Black1,
        // sgray
        (18, 8, 8) => Pixels::Gray8,
        // srgb
        (19, 8, 24) => Pixels::Rgb8,
        _ => {
            return Err(invalid(format!(
                "PWG raster color space {color_space} at {bits_per_pixel} bits per pixel is not supported (black_1, sgray_8, srgb_8)"
            )));
        }
    };
    let spec = PageSpec {
        width: get(372),
        height: get(376),
        dpi_x: get(276),
        dpi_y: get(280),
        pixels,
    }
    .validate()?;
    if u64::from(get(392)) != pixels.bytes_per_line(spec.width) {
        return Err(invalid("a PWG raster page header has a wrong BytesPerLine"));
    }
    Ok(spec)
}

/// Decodes an Apple raster (URF) stream into a PDF.
/// Errors: `invalid_document`, `too_many_pages`, `payload_too_large`.
pub(crate) fn urf_to_pdf(data: &[u8]) -> Result<RasterPdf, AgentError> {
    let mut input = data
        .strip_prefix(URF_MAGIC)
        .ok_or_else(|| invalid("Apple raster data must start with UNIRAST"))?;
    let count = be_u32(take(&mut input, 4)?, 0);
    let mut writer = PdfWriter::new();
    // Some senders leave the page count 0; then the data decides.
    while !input.is_empty() && (count == 0 || writer.pages < count) {
        let header = take(&mut input, URF_PAGE_HEADER_LEN)?;
        writer.page(urf_page(header)?, &mut input)?;
    }
    writer.finish()
}

/// The page geometry from a 32-byte URF page header: bits per pixel, color
/// space, duplex, quality, 8 reserved bytes, width, height, resolution and 8
/// reserved bytes.
fn urf_page(header: &[u8]) -> Result<PageSpec, AgentError> {
    let (bits_per_pixel, color_space) = (header[0], header[1]);
    let pixels = match (bits_per_pixel, color_space) {
        // sGray, gray
        (8, 0 | 4) => Pixels::Gray8,
        // sRGB, Adobe RGB, device RGB
        (24, 1 | 3 | 5) => Pixels::Rgb8,
        _ => {
            return Err(invalid(format!(
                "Apple raster color space {color_space} at {bits_per_pixel} bits per pixel is not supported (W8, SRGB24)"
            )));
        }
    };
    let dpi = be_u32(header, 20);
    PageSpec {
        width: be_u32(header, 12),
        height: be_u32(header, 16),
        dpi_x: dpi,
        dpi_y: dpi,
        pixels,
    }
    .validate()
}

/// Decompresses one page from `input`, handing every line to `sink`.
fn decompress(
    input: &mut &[u8],
    spec: &PageSpec,
    sink: &mut impl FnMut(&[u8]) -> Result<(), AgentError>,
) -> Result<(), AgentError> {
    let unit = spec.pixels.unit();
    let bytes_per_line = usize::try_from(spec.pixels.bytes_per_line(spec.width))
        .map_err(|_| invalid("a raster line is too long"))?;
    let white = spec.pixels.white();
    let mut line = vec![0u8; bytes_per_line];
    let mut y = 0;
    while y < spec.height {
        let repeat = u32::from(take(input, 1)?[0]) + 1;
        let mut x = 0;
        while x < bytes_per_line {
            let control = take(input, 1)?[0];
            if control == 128 {
                line[x..].fill(white);
                x = bytes_per_line;
                continue;
            }
            let units = if control < 128 {
                usize::from(control) + 1
            } else {
                257 - usize::from(control)
            };
            let end = x + units * unit;
            if end > bytes_per_line {
                return Err(invalid("a raster run crosses the end of its line"));
            }
            if control < 128 {
                let pixel = take(input, unit)?;
                for slot in line[x..end].chunks_exact_mut(unit) {
                    slot.copy_from_slice(pixel);
                }
            } else {
                line[x..end].copy_from_slice(take(input, end - x)?);
            }
            x = end;
        }
        let lines = repeat.min(spec.height - y);
        for _ in 0..lines {
            sink(&line)?;
        }
        y += lines;
    }
    Ok(())
}

/// Builds the PDF page by page; each page is one Flate-compressed image
/// drawn at its physical size.
struct PdfWriter {
    document: Document,
    pages_id: lopdf::ObjectId,
    kids: Vec<Object>,
    pages: u32,
    first: Option<PageSpec>,
    decoded: u64,
    encoded: usize,
}

impl PdfWriter {
    fn new() -> Self {
        let mut document = Document::with_version("1.4");
        let pages_id = document.new_object_id();
        Self {
            document,
            pages_id,
            kids: Vec::new(),
            pages: 0,
            first: None,
            decoded: 0,
            encoded: 0,
        }
    }

    fn page(&mut self, spec: PageSpec, input: &mut &[u8]) -> Result<(), AgentError> {
        if self.pages >= crate::document::MAX_PAGES {
            return Err(AgentError::new(
                ErrorCode::TooManyPages,
                format!(
                    "the raster has more than {} pages",
                    crate::document::MAX_PAGES
                ),
            ));
        }
        self.decoded += spec.pixels.bytes_per_line(spec.width) * u64::from(spec.height);
        if self.decoded > MAX_DECODED_BYTES {
            return Err(too_large());
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        decompress(input, &spec, &mut |line| {
            encoder
                .write_all(line)
                .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))
        })?;
        let image = encoder
            .finish()
            .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?;
        self.encoded += image.len();
        if self.encoded > crate::job::MAX_DOCUMENT_BYTES {
            return Err(too_large());
        }
        let (color_space, bits) = match spec.pixels {
            Pixels::Black1 => ("DeviceGray", 1),
            Pixels::Gray8 => ("DeviceGray", 8),
            Pixels::Rgb8 => ("DeviceRGB", 8),
        };
        let mut info = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(spec.width),
            "Height" => i64::from(spec.height),
            "ColorSpace" => color_space,
            "BitsPerComponent" => bits,
            "Filter" => "FlateDecode",
        };
        if spec.pixels == Pixels::Black1 {
            // PWG black_1 uses 1 for black; PDF gray uses 1 for white.
            info.set("Decode", vec![1.into(), 0.into()]);
        }
        let image_id = self.document.add_object(Stream::new(info, image));
        let points = |pixels: u32, dpi: u32| f64::from(pixels) * 72.0 / f64::from(dpi);
        let (width, height) = (
            points(spec.width, spec.dpi_x),
            points(spec.height, spec.dpi_y),
        );
        let content = format!("q {width} 0 0 {height} 0 0 cm /Im0 Do Q\n");
        let content_id = self
            .document
            .add_object(Stream::new(lopdf::Dictionary::new(), content.into_bytes()));
        let page_id = self.document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => self.pages_id,
            "MediaBox" => vec![0.into(), 0.into(), Object::Real(width), Object::Real(height)],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Im0" => image_id },
            },
            "Contents" => content_id,
        });
        self.kids.push(page_id.into());
        self.pages += 1;
        self.first.get_or_insert(spec);
        Ok(())
    }

    fn finish(mut self) -> Result<RasterPdf, AgentError> {
        let Some(first) = self.first else {
            return Err(invalid("the raster has no pages"));
        };
        self.document.set_object(
            self.pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => self.kids,
                "Count" => i64::from(self.pages),
            },
        );
        let catalog_id = self.document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => self.pages_id,
        });
        self.document.trailer.set("Root", catalog_id);
        let mut pdf = Vec::with_capacity(self.encoded + 4096);
        self.document.save_to(&mut pdf).map_err(|err| {
            AgentError::new(ErrorCode::Internal, format!("cannot write the PDF: {err}"))
        })?;
        Ok(RasterPdf {
            pdf,
            page_mm: first.size_mm(),
        })
    }
}

fn too_large() -> AgentError {
    AgentError::new(
        ErrorCode::PayloadTooLarge,
        "the raster document is too large to print",
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A PWG page header for `pixels`, as CUPS and the agent's encoder
    /// write it.
    pub(crate) fn pwg_header(pixels: Pixels, width: u32, height: u32, dpi: u32) -> Vec<u8> {
        let mut header = vec![0u8; PWG_HEADER_LEN];
        header[..10].copy_from_slice(b"PwgRaster\0");
        let mut put = |offset: usize, value: u32| {
            header[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        };
        let (color_space, bits_per_color, bits_per_pixel) = match pixels {
            Pixels::Black1 => (3, 1, 1),
            Pixels::Gray8 => (18, 8, 8),
            Pixels::Rgb8 => (19, 8, 24),
        };
        put(276, dpi);
        put(280, dpi);
        put(372, width);
        put(376, height);
        put(384, bits_per_color);
        put(388, bits_per_pixel);
        put(392, pixels.bytes_per_line(width) as u32);
        put(400, color_space);
        header
    }

    pub(crate) fn urf_header(
        bits: u8,
        color_space: u8,
        width: u32,
        height: u32,
        dpi: u32,
    ) -> Vec<u8> {
        let mut header = vec![0u8; URF_PAGE_HEADER_LEN];
        header[0] = bits;
        header[1] = color_space;
        header[2] = 1;
        header[3] = 4;
        header[12..16].copy_from_slice(&width.to_be_bytes());
        header[16..20].copy_from_slice(&height.to_be_bytes());
        header[20..24].copy_from_slice(&dpi.to_be_bytes());
        header
    }

    fn lines(spec: &PageSpec, data: &[u8]) -> Vec<Vec<u8>> {
        let mut input = data;
        let mut out = Vec::new();
        decompress(&mut input, spec, &mut |line| {
            out.push(line.to_vec());
            Ok(())
        })
        .unwrap();
        assert!(input.is_empty(), "every byte is consumed");
        out
    }

    fn spec(pixels: Pixels, width: u32, height: u32) -> PageSpec {
        PageSpec {
            width,
            height,
            dpi_x: 300,
            dpi_y: 300,
            pixels,
        }
    }

    #[test]
    fn decodes_runs_literals_fills_and_repeats() {
        // Line 1, three times: run of 3 x 0x10, literal of 2 (0xFF is
        // 257 - 255 units), run of 1 x 0x40. Line 2: literal of 2, then
        // fill with white.
        let data = [
            2, 2, 0x10, 0xFF, 0x20, 0x30, 0, 0x40, 0, 0xFF, 0x01, 0x07, 0x80,
        ];
        let gray = spec(Pixels::Gray8, 6, 4);
        assert_eq!(
            lines(&gray, &data),
            [
                vec![0x10, 0x10, 0x10, 0x20, 0x30, 0x40],
                vec![0x10, 0x10, 0x10, 0x20, 0x30, 0x40],
                vec![0x10, 0x10, 0x10, 0x20, 0x30, 0x40],
                vec![0x01, 0x07, 0xFF, 0xFF, 0xFF, 0xFF],
            ]
        );
    }

    #[test]
    fn rgb_units_are_pixels_and_black_fills_with_zero() {
        // Run of 2 RGB pixels, then fill.
        let rgb = spec(Pixels::Rgb8, 3, 1);
        assert_eq!(
            lines(&rgb, &[0, 1, 9, 8, 7, 0x80]),
            [vec![9, 8, 7, 9, 8, 7, 0xFF, 0xFF, 0xFF]]
        );
        // 1-bit: 10 pixels are 2 bytes; a literal of 2, then a run of 1 and
        // a fill (white is 0).
        let black = spec(Pixels::Black1, 10, 1);
        assert_eq!(lines(&black, &[0, 0xFF, 0xC0, 0x01]), [vec![0xC0, 0x01]]);
        assert_eq!(lines(&black, &[0, 0, 0xAA, 0x80]), [vec![0xAA, 0x00]]);
    }

    #[test]
    fn refuses_runs_past_the_line_and_truncated_data() {
        let gray = spec(Pixels::Gray8, 2, 1);
        let mut input: &[u8] = &[0, 2, 0x00];
        assert_eq!(
            decompress(&mut input, &gray, &mut |_| Ok(()))
                .unwrap_err()
                .code,
            ErrorCode::InvalidDocument
        );
        let mut input: &[u8] = &[0, 0xFF, 0x01];
        assert_eq!(
            decompress(&mut input, &gray, &mut |_| Ok(()))
                .unwrap_err()
                .code,
            ErrorCode::InvalidDocument
        );
    }

    /// Image streams of the PDF, decompressed, with their dictionaries.
    pub(crate) fn pdf_images(pdf: &[u8]) -> Vec<(lopdf::Dictionary, Vec<u8>, [f64; 4])> {
        let document = Document::load_mem(pdf).unwrap();
        document
            .get_pages()
            .values()
            .map(|&page_id| {
                let page = document.get_dictionary(page_id).unwrap();
                let media: Vec<f64> = page
                    .get(b"MediaBox")
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_float_f64().unwrap())
                    .collect();
                let resources = page.get(b"Resources").unwrap().as_dict().unwrap();
                let xobjects = resources.get(b"XObject").unwrap().as_dict().unwrap();
                let id = xobjects.get(b"Im0").unwrap().as_reference().unwrap();
                let stream = document.get_object(id).unwrap().as_stream().unwrap();
                (
                    stream.dict.clone(),
                    stream.decompressed_content().unwrap(),
                    [media[0], media[1], media[2], media[3]],
                )
            })
            .collect()
    }

    #[test]
    fn pwg_pages_become_pdf_images_at_their_resolution() {
        let mut data = PWG_SYNC.to_vec();
        // Page 1: 4 x 2 gray at 72 dpi; one line repeated twice.
        data.extend(pwg_header(Pixels::Gray8, 4, 2, 72));
        data.extend([1, 0xFD, 0x00, 0x40, 0x80, 0xC0]);
        // Page 2: 9 x 1 black at 144 dpi, 2 bytes per line.
        data.extend(pwg_header(Pixels::Black1, 9, 1, 144));
        data.extend([0, 0, 0xF0, 0x80]);
        let raster = pwg_to_pdf(&data).unwrap();
        let (w, h) = raster.page_mm;
        assert!((w - 4.0 * 25.4 / 72.0).abs() < 1e-4 && (h - 2.0 * 25.4 / 72.0).abs() < 1e-4);
        let pages = pdf_images(&raster.pdf);
        assert_eq!(pages.len(), 2);
        let (gray, pixels, media) = &pages[0];
        assert_eq!(
            gray.get(b"ColorSpace").unwrap().as_name().unwrap(),
            b"DeviceGray"
        );
        assert_eq!(gray.get(b"BitsPerComponent").unwrap().as_i64().unwrap(), 8);
        assert_eq!(*pixels, [0x00, 0x40, 0x80, 0xC0, 0x00, 0x40, 0x80, 0xC0]);
        assert_eq!(*media, [0.0, 0.0, 4.0, 2.0]);
        let (black, pixels, media) = &pages[1];
        assert_eq!(black.get(b"BitsPerComponent").unwrap().as_i64().unwrap(), 1);
        assert!(black.get(b"Decode").is_ok(), "1 means black");
        assert_eq!(*pixels, [0xF0, 0x00]);
        assert_eq!(*media, [0.0, 0.0, 4.5, 0.5]);
    }

    #[test]
    fn urf_pages_decode_gray_and_rgb() {
        let mut data = URF_MAGIC.to_vec();
        data.extend(2u32.to_be_bytes());
        // Gray (sGray) 3 x 1 at 300 dpi: literal of 3.
        data.extend(urf_header(8, 0, 3, 1, 300));
        data.extend([0, 0xFE, 1, 2, 3]);
        // sRGB 2 x 2 at 300 dpi: one line of a red run, repeated.
        data.extend(urf_header(24, 1, 2, 2, 300));
        data.extend([1, 1, 0xFF, 0x00, 0x00]);
        let raster = urf_to_pdf(&data).unwrap();
        let pages = pdf_images(&raster.pdf);
        assert_eq!(pages[0].1, [1, 2, 3]);
        assert_eq!(
            pages[1].0.get(b"ColorSpace").unwrap().as_name().unwrap(),
            b"DeviceRGB"
        );
        assert_eq!(pages[1].1, [255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0]);
        assert_eq!(pages[1].2, [0.0, 0.0, 0.48, 0.48]);
    }

    #[test]
    fn refuses_unsupported_layouts_and_bad_headers() {
        let mut data = URF_MAGIC.to_vec();
        data.extend(1u32.to_be_bytes());
        data.extend(urf_header(32, 6, 1, 1, 300));
        data.push(0);
        assert_eq!(
            urf_to_pdf(&data).unwrap_err().code,
            ErrorCode::InvalidDocument
        );
        assert_eq!(
            urf_to_pdf(b"UNIRAST\0\0\0\0\0").unwrap_err().code,
            ErrorCode::InvalidDocument
        );
        assert_eq!(
            pwg_to_pdf(b"%PDF-1.4").unwrap_err().code,
            ErrorCode::InvalidDocument
        );
        let mut huge = PWG_SYNC.to_vec();
        huge.extend(pwg_header(Pixels::Gray8, 60_000, 60_000, 300));
        assert_eq!(
            pwg_to_pdf(&huge).unwrap_err().code,
            ErrorCode::InvalidDocument
        );
    }
}

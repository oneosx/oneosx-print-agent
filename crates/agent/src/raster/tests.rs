//! Rendering tests with small handwritten PDFs and generated images.

// Page selections are lists of ranges, often a single one.
#![allow(clippy::single_range_in_vec_init)]

use std::io::Cursor;
use std::ops::RangeInclusive;

use image::codecs::jpeg::{JpegEncoder, PixelDensity};
use image::{GrayImage, ImageEncoder as _, ImageFormat, Luma};

use super::{
    Bitmap, MediaRender, PageRaster, RasterRequest, TargetPage, document_to_commands,
    media_bitmaps, render_pages, to_bitmap,
};
use crate::error::{AgentError, ErrorCode};
use crate::model::{
    Calibration, CommandLanguage, Halftone, Media, Orientation, PrinterProfile, Scale,
};
use crate::system::Document;

/// A PDF whose pages share a Helvetica font (`/F1`) and a Type3 font
/// (`/F2`) drawing code `a` as a filled em square. Each page is
/// `(width pt, height pt, content stream, extra page dictionary entries)`.
fn pdf(pages: &[(u32, u32, &str, &str)]) -> Vec<u8> {
    let square = "1000 0 0 0 1000 1000 d1 0 0 1000 1000 re f";
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        String::new(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [0.001 0 0 0.001 0 0] \
         /CharProcs << /square 5 0 R >> /Encoding << /Type /Encoding /Differences [97 /square] >> \
         /FirstChar 97 /LastChar 97 /Widths [1000] /Resources << >> >>"
            .to_owned(),
        format!("<< /Length {} >>\nstream\n{square}\nendstream", square.len() + 1),
    ];
    let mut kids = Vec::new();
    for (width, height, content, extra) in pages {
        let page = objects.len() + 1;
        kids.push(format!("{page} 0 R"));
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] \
             /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents {} 0 R {extra} >>",
            page + 1
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len() + 1
        ));
    }
    objects[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pages.len()
    );
    assemble(&objects, "")
}

fn assemble(objects: &[String], trailer_extra: &str) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R {trailer_extra} >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn request(width_mm: f32, height_mm: Option<f32>, dpi: u16) -> RasterRequest {
    RasterRequest {
        dpi_x: dpi,
        dpi_y: dpi,
        page: TargetPage {
            width_mm,
            height_mm,
        },
        orientation: None,
        scale: Scale::Actual,
        pages: None,
        color: false,
    }
}

fn render(document: &Document, request: &RasterRequest) -> Result<Vec<PageRaster>, AgentError> {
    let mut pages = Vec::new();
    let count = render_pages(document, request, &mut |page| {
        pages.push(page);
        Ok(())
    })?;
    assert_eq!(count as usize, pages.len());
    Ok(pages)
}

fn render_one(document: &Document, request: &RasterRequest) -> PageRaster {
    let mut pages = render(document, request).unwrap();
    assert_eq!(pages.len(), 1);
    pages.remove(0)
}

fn error(document: &Document, request: &RasterRequest) -> ErrorCode {
    render(document, request).unwrap_err().code
}

/// Asserts that the gray page is black exactly inside `x` x `y` (pixel
/// ranges) and white elsewhere, allowing anti-aliased values only within
/// one pixel of the edges.
fn assert_black_rect(page: &PageRaster, x: RangeInclusive<i64>, y: RangeInclusive<i64>) {
    assert_eq!(page.channels, 1);
    let near_edge = |v: i64, range: &RangeInclusive<i64>| {
        (v - range.start()).abs() <= 1 || (v - range.end()).abs() <= 1
    };
    for row in 0..i64::from(page.height) {
        for column in 0..i64::from(page.width) {
            let value = page.data[(row * i64::from(page.width) + column) as usize];
            let inside = x.contains(&column) && y.contains(&row);
            let edge = (near_edge(column, &x) && y.contains(&row))
                || (near_edge(row, &y) && x.contains(&column));
            if edge {
                continue;
            }
            if inside {
                assert!(value < 16, "({column}, {row}) = {value}, expected black");
            } else {
                assert!(value > 239, "({column}, {row}) = {value}, expected white");
            }
        }
    }
}

fn black_columns_in_row(page: &PageRaster, row: u32) -> usize {
    let start = (row * page.width) as usize;
    page.data[start..start + page.width as usize]
        .iter()
        .filter(|&&v| v < 128)
        .count()
}

#[test]
fn pdf_rectangle_renders_at_actual_size_on_white() {
    // 1 x 1 inch page, left half filled, rendered at 100 dpi on a 1 inch
    // square label.
    let document = Document::Pdf(pdf(&[(72, 72, "0 0 36 72 re f", "")]));
    let page = render_one(&document, &request(25.4, Some(25.4), 100));
    assert_eq!((page.width, page.height), (100, 100));
    assert_eq!(page.data.len(), 100 * 100);
    assert_black_rect(&page, 0..=49, 0..=99);
    // The vertical edge falls on a pixel boundary: no gray at all.
    assert!(page.data.iter().all(|&v| v == 0 || v == 255));
}

#[test]
fn pdf_rgb_output() {
    let document = Document::Pdf(pdf(&[(72, 72, "1 0 0 rg 0 0 36 72 re f", "")]));
    let mut request = request(25.4, Some(25.4), 50);
    request.color = true;
    let page = render_one(&document, &request);
    assert_eq!(page.channels, 3);
    assert_eq!(page.data.len(), 50 * 50 * 3);
    assert_eq!(&page.data[..3], &[255, 0, 0]);
    assert_eq!(&page.data[49 * 3..50 * 3], &[255, 255, 255]);
}

#[test]
fn pdf_text_with_a_standard_font() {
    // "H" in 60 pt Helvetica: baseline 12 pt, left 6 pt. The glyph spans
    // about 6..49 pt horizontally and 12..55 pt above the bottom.
    let document = Document::Pdf(pdf(&[(72, 72, "BT /F1 60 Tf 6 12 Td (H) Tj ET", "")]));
    let page = render_one(&document, &request(25.4, Some(25.4), 100));
    let mut dark = 0;
    for row in 0..100u32 {
        for column in 0..100u32 {
            if page.data[(row * 100 + column) as usize] < 128 {
                dark += 1;
                assert!((8..=70).contains(&column), "dark pixel at x {column}");
                assert!((22..=85).contains(&row), "dark pixel at y {row}");
            }
        }
    }
    assert!((400..3000).contains(&dark), "{dark} dark pixels");
    // Two stems and a bar: the middle row crosses the glyph three times
    // as black-white-black.
    assert!(black_columns_in_row(&page, 40) > 10);
}

#[test]
fn pdf_text_with_an_embedded_type3_font() {
    // Code `a` draws a 36 x 36 pt square at the bottom-left corner.
    let document = Document::Pdf(pdf(&[(72, 72, "BT /F2 36 Tf 0 0 Td (a) Tj ET", "")]));
    let page = render_one(&document, &request(25.4, Some(25.4), 100));
    assert_black_rect(&page, 0..=49, 50..=99);
}

#[test]
fn landscape_page_turns_clockwise_onto_a_portrait_label() {
    // 2 x 1 inch page with a 0.5 inch square at its bottom-left corner.
    let document = Document::Pdf(pdf(&[(144, 72, "0 0 36 36 re f", "")]));
    // Portrait label 1 x 2 inch: turned clockwise, the bottom-left corner
    // becomes the top-left.
    let page = render_one(&document, &request(25.4, Some(50.8), 100));
    assert_eq!((page.width, page.height), (100, 200));
    assert_black_rect(&page, 0..=49, 0..=49);

    // An explicit landscape orientation keeps the page as it is: the
    // square stays at the bottom-left of the 1 inch high content.
    let mut landscape = request(25.4, Some(50.8), 100);
    landscape.orientation = Some(Orientation::Landscape);
    let page = render_one(&document, &landscape);
    assert_black_rect(&page, 0..=49, 50..=99);

    // An explicit portrait orientation turns it, whatever the label.
    let mut portrait = request(50.8, Some(25.4), 100);
    portrait.orientation = Some(Orientation::Portrait);
    let page = render_one(&document, &portrait);
    assert_eq!((page.width, page.height), (200, 100));
    assert_black_rect(&page, 0..=49, 0..=49);

    // Continuous rolls never turn pages by themselves.
    let page = render_one(&document, &request(50.8, None, 100));
    assert_eq!((page.width, page.height), (200, 100));
    assert_black_rect(&page, 0..=49, 50..=99);
}

#[test]
fn pdf_page_rotation_attribute_is_honoured() {
    // /Rotate 90 shows the 2 x 1 inch page as 1 x 2 inch, turned clockwise.
    let document = Document::Pdf(pdf(&[(144, 72, "0 0 36 36 re f", "/Rotate 90")]));
    let page = render_one(&document, &request(25.4, Some(50.8), 100));
    assert_eq!((page.width, page.height), (100, 200));
    assert_black_rect(&page, 0..=49, 0..=49);
}

#[test]
fn placement_actual_fit_and_fill() {
    // 1 x 2 inch page with its top half filled, on a 2 x 2 inch label.
    let document = Document::Pdf(pdf(&[(72, 144, "0 72 72 72 re f", "")]));
    let mut request = request(50.8, Some(50.8), 100);

    request.scale = Scale::Actual;
    assert_black_rect(&render_one(&document, &request), 0..=99, 0..=99);

    // Fit: 1:1 height-bound, centered horizontally.
    request.scale = Scale::Fit;
    assert_black_rect(&render_one(&document, &request), 50..=149, 0..=99);

    // Fill: doubled to cover the width, 2 x 4 inch centered vertically;
    // its top half covers the label's top half.
    request.scale = Scale::Fill;
    assert_black_rect(&render_one(&document, &request), 0..=199, 0..=99);
}

#[test]
fn continuous_media_take_the_content_height() {
    let document = Document::Pdf(pdf(&[(72, 144, "0 72 72 72 re f", "")]));
    let mut request = request(50.8, None, 100);

    // Actual keeps the physical size: 1 x 2 inch on a 2 inch roll.
    let page = render_one(&document, &request);
    assert_eq!((page.width, page.height), (200, 200));
    assert_black_rect(&page, 0..=99, 0..=99);

    // Fit and fill scale to the roll width.
    for scale in [Scale::Fit, Scale::Fill] {
        request.scale = scale;
        let page = render_one(&document, &request);
        assert_eq!((page.width, page.height), (200, 400));
        assert_black_rect(&page, 0..=199, 0..=199);
    }
}

#[test]
fn page_selection_skips_pages_past_the_end() {
    // Page n fills a strip n quarter inches wide.
    let document = Document::Pdf(pdf(&[
        (72, 72, "0 0 18 72 re f", ""),
        (72, 72, "0 0 36 72 re f", ""),
        (72, 72, "0 0 54 72 re f", ""),
    ]));
    let mut request = request(25.4, Some(25.4), 100);
    let widths = |request: &RasterRequest| -> Vec<usize> {
        render(&document, request)
            .unwrap()
            .iter()
            .map(|page| black_columns_in_row(page, 50))
            .collect()
    };
    assert_eq!(widths(&request), [25, 50, 75]);

    request.pages = Some(vec![2..=2, 3..=9]);
    assert_eq!(widths(&request), [50, 75]);
    request.pages = Some(vec![1..=1, 3..=3]);
    assert_eq!(widths(&request), [25, 75]);

    for pages in [vec![4..=6], vec![3..=3, 1..=1], vec![0..=1], vec![]] {
        request.pages = Some(pages);
        assert_eq!(error(&document, &request), ErrorCode::InvalidPageRange);
    }
}

#[test]
fn page_count_is_capped() {
    let pages = vec![(72, 72, "0 0 1 1 re f", ""); 1001];
    let document = Document::Pdf(pdf(&pages));
    let mut request = request(10.0, Some(10.0), 100);
    assert_eq!(error(&document, &request), ErrorCode::TooManyPages);
    request.pages = Some(vec![1..=1000]);
    assert_eq!(render(&document, &request).unwrap().len(), 1000);
    request.pages = Some(vec![1..=1001]);
    assert_eq!(error(&document, &request), ErrorCode::TooManyPages);
}

#[test]
fn unreadable_and_encrypted_pdfs_are_invalid_documents() {
    let request = request(25.4, Some(25.4), 100);
    let garbage = Document::Pdf(b"%PDF-1.4\nthis is not a PDF\n%%EOF\n".to_vec());
    assert_eq!(error(&garbage, &request), ErrorCode::InvalidDocument);

    // Standard security handler whose user password is not empty.
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] >>".to_owned(),
        format!(
            "<< /Filter /Standard /V 1 /R 2 /P -4 /O <{}> /U <{}> >>",
            "11".repeat(32),
            "22".repeat(32)
        ),
    ];
    let encrypted = Document::Pdf(assemble(
        &objects,
        &format!("/Encrypt 4 0 R /ID [<{0}> <{0}>]", "33".repeat(16)),
    ));
    assert_eq!(error(&encrypted, &request), ErrorCode::InvalidDocument);

    let image = Document::Image(b"GIF89a".to_vec());
    assert_eq!(error(&image, &request), ErrorCode::InvalidDocument);
}

#[test]
fn oversized_pages_fail_before_allocating() {
    let document = Document::Pdf(pdf(&[(72, 72, "0 0 1 1 re f", "")]));
    // 300 x 2000 mm at 600 dpi is 7087 x 47244 pixels: 335 megapixels.
    let request = request(300.0, Some(2000.0), 600);
    assert_eq!(error(&document, &request), ErrorCode::RenderFailed);
}

#[test]
fn tall_pages_render_in_bands() {
    // 4 x 80 inch at 300 dpi: 1200 x 24000 pixels, more than one band.
    let document = Document::Pdf(pdf(&[(288, 5760, "0 0 144 5760 re f", "")]));
    let page = render_one(&document, &request(101.6, Some(2032.0), 300));
    assert_eq!((page.width, page.height), (1200, 24000));
    for row in [0, 13_980, 13_981, 23_999] {
        assert_eq!(black_columns_in_row(&page, row), 600, "row {row}");
    }
}

/// CRC-32 (IEEE) for PNG chunks.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Encodes `image` as PNG with an optional density in pixels per metre.
fn png(image: &GrayImage, pixels_per_metre: Option<u32>) -> Vec<u8> {
    let mut out = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    if let Some(density) = pixels_per_metre {
        let mut chunk = b"pHYs".to_vec();
        chunk.extend_from_slice(&density.to_be_bytes());
        chunk.extend_from_slice(&density.to_be_bytes());
        chunk.push(1);
        let mut bytes = 9u32.to_be_bytes().to_vec();
        bytes.extend_from_slice(&chunk);
        bytes.extend_from_slice(&crc32(&chunk).to_be_bytes());
        // After the signature (8) and IHDR (25).
        out.splice(33..33, bytes);
    }
    out
}

/// A `width` x `height` image, black where `x < black_columns`.
fn stripe(width: u32, height: u32, black_columns: u32) -> GrayImage {
    GrayImage::from_fn(width, height, |x, _| {
        Luma([if x < black_columns { 0 } else { 255 }])
    })
}

#[test]
fn png_at_the_printer_resolution_is_copied_exactly() {
    // 40 x 20 pixels at 100 dpi (3937 pixels per metre) on a 0.4 x 0.2 inch
    // label at 100 dpi.
    let source = GrayImage::from_fn(40, 20, |x, y| Luma([((x * 7 + y * 13) % 256) as u8]));
    let document = Document::Image(png(&source, Some(3937)));
    let page = render_one(&document, &request(10.16, Some(5.08), 100));
    assert_eq!((page.width, page.height), (40, 20));
    assert_eq!(page.data, source.into_raw());
}

#[test]
fn png_without_density_is_96_dpi() {
    // 96 pixels at 96 dpi are one inch: 200 pixels at 200 dpi.
    let document = Document::Image(png(&stripe(96, 48, 48), None));
    let page = render_one(&document, &request(50.8, Some(50.8), 200));
    assert_eq!(black_columns_in_row(&page, 10), 100);
    assert_eq!(black_columns_in_row(&page, 150), 0);
    assert!(page.data[100 * 400..].iter().all(|&v| v == 255));
}

#[test]
fn png_alpha_is_composited_on_white() {
    let mut source = image::RgbaImage::new(2, 1);
    source.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
    source.put_pixel(1, 0, image::Rgba([0, 0, 0, 255]));
    let mut bytes = Vec::new();
    source
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .unwrap();
    // 2 pixels at 96 dpi on a 2 / 96 inch label at 96 dpi.
    let mut request = request(2.0 * 25.4 / 96.0, Some(25.4 / 96.0), 96);
    request.scale = Scale::Actual;
    let page = render_one(&Document::Image(bytes), &request);
    assert_eq!(page.data, [255, 0]);
}

#[test]
fn jpeg_exif_orientation_and_density_are_applied() {
    // 64 x 32 stored, left 16 columns black, 100 dpi, EXIF orientation 6
    // (shown turned 90° clockwise): displayed as 32 x 64 with the top 16
    // rows black.
    let source = stripe(64, 32, 16);
    let mut bytes = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut bytes, 100);
    encoder.set_pixel_density(PixelDensity::dpi(100));
    encoder
        .set_exif_metadata(vec![
            b'M', b'M', 0, 42, 0, 0, 0, 8, // TIFF header
            0, 1, // one entry
            0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0, // Orientation = 6
            0, 0, 0, 0, // no next IFD
        ])
        .unwrap();
    encoder
        .write_image(source.as_raw(), 64, 32, image::ExtendedColorType::L8)
        .unwrap();
    let document = Document::Image(bytes);
    // 0.32 x 0.64 inch label at 100 dpi.
    let page = render_one(&document, &request(8.128, Some(16.256), 100));
    assert_eq!((page.width, page.height), (32, 64));
    for row in 0..64 {
        let expected = if row < 16 { 32 } else { 0 };
        let row_pixels = &page.data[row * 32..(row + 1) * 32];
        // JPEG is lossy: stay clear of the edge.
        if row == 15 || row == 16 {
            continue;
        }
        assert_eq!(
            row_pixels.iter().filter(|&&v| v < 128).count(),
            expected,
            "row {row}"
        );
    }
}

#[test]
fn image_pages_and_scaling() {
    // 1 x 2 inch image (96 x 192 at 96 dpi), black top half.
    let source = GrayImage::from_fn(96, 192, |_, y| Luma([if y < 96 { 0 } else { 255 }]));
    let document = Document::Image(png(&source, None));
    let mut request = request(50.8, Some(50.8), 100);
    request.scale = Scale::Fit;
    assert_black_rect(&render_one(&document, &request), 50..=149, 0..=99);
    request.scale = Scale::Fill;
    assert_black_rect(&render_one(&document, &request), 0..=199, 0..=99);

    // Continuous fit: 2 inch roll, 4 inch long page.
    let mut continuous = self::request(50.8, None, 100);
    continuous.scale = Scale::Fit;
    let page = render_one(&document, &continuous);
    assert_eq!((page.width, page.height), (200, 400));
    assert_black_rect(&page, 0..=199, 0..=199);

    // An image is one page.
    request.pages = Some(vec![1..=3]);
    assert_eq!(render(&document, &request).unwrap().len(), 1);
    request.pages = Some(vec![2..=3]);
    assert_eq!(error(&document, &request), ErrorCode::InvalidPageRange);
}

fn gray(width: u32, height: u32, values: &[u8]) -> PageRaster {
    PageRaster {
        width,
        height,
        channels: 1,
        data: values.to_vec(),
    }
}

#[test]
fn threshold_is_luminance_below_half() {
    let page = gray(10, 1, &[0, 127, 128, 255, 96, 96, 96, 96, 200, 10]);
    assert_eq!(
        to_bitmap(&page, Halftone::Threshold),
        Bitmap {
            width: 10,
            height: 1,
            stride: 2,
            bits: vec![0b1100_1111, 0b0100_0000],
        }
    );
    // Rec. 601: red is dark (76), green is light (150), blue is dark (29).
    let rgb = PageRaster {
        width: 3,
        height: 1,
        channels: 3,
        data: vec![255, 0, 0, 0, 255, 0, 0, 0, 255],
    };
    assert_eq!(to_bitmap(&rgb, Halftone::Threshold).bits, [0b1010_0000]);
}

#[test]
fn dithering_diffuses_the_error() {
    // 96: black (error 96, 42 right), 138: white (error -117, -51 right),
    // 45: black (error 45, 19 right), 115: black.
    let page = gray(4, 1, &[96, 96, 96, 96]);
    assert_eq!(to_bitmap(&page, Halftone::Dither).bits, [0b1011_0000]);
    assert_eq!(to_bitmap(&page, Halftone::Threshold).bits, [0b1111_0000]);

    // Mid gray: thresholding prints nothing, dithering about half.
    let page = gray(64, 64, &[128; 64 * 64]);
    assert!(
        to_bitmap(&page, Halftone::Threshold)
            .bits
            .iter()
            .all(|&b| b == 0)
    );
    let black: u32 = to_bitmap(&page, Halftone::Dither)
        .bits
        .iter()
        .map(|b| b.count_ones())
        .sum();
    assert!((1900..=2200).contains(&black), "{black} of 4096 black");

    // Pure black and white are unchanged.
    let page = gray(
        9,
        2,
        &[
            0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255,
        ],
    );
    assert_eq!(
        to_bitmap(&page, Halftone::Dither),
        to_bitmap(&page, Halftone::Threshold)
    );
}

fn profile(language: CommandLanguage, media: Option<Media>) -> PrinterProfile {
    PrinterProfile {
        language,
        dpi: 100,
        encoding: "gbk".to_owned(),
        media,
        calibration: Default::default(),
    }
}

const MEDIA: Media = Media {
    width_mm: 10.16,
    height_mm: Some(5.08),
    gap_mm: 2.0,
};

#[test]
fn document_to_tspl_commands() {
    // 40 x 20 pixels at 100 dpi, left 10 columns black.
    let document = Document::Image(png(&stripe(40, 20, 10), Some(3937)));
    let (bytes, pages) = document_to_commands(
        &document,
        &profile(CommandLanguage::Tspl, Some(MEDIA)),
        None,
        Scale::Actual,
        None,
        Halftone::Threshold,
        2,
    )
    .unwrap();
    assert_eq!(pages, 1);
    let mut expected =
        b"SIZE 10.2 mm,5.1 mm\r\nGAP 2 mm,0 mm\r\nDIRECTION 1\r\nREFERENCE 0,0\r\nCLS\r\nBITMAP 0,0,5,20,0,"
            .to_vec();
    for _ in 0..20 {
        // Inverted: 10 black dots are 0 bits.
        expected.extend_from_slice(&[0x00, 0x3F, 0xFF, 0xFF, 0xFF]);
    }
    expected.extend_from_slice(b"\r\nPRINT 1,2\r\n");
    assert_eq!(bytes, expected);
}

#[test]
fn document_to_escpos_repeats_pages_for_copies() {
    let document = Document::Pdf(pdf(&[(29, 15, "0 0 29 15 re f", ""), (29, 15, "", "")]));
    let profile = profile(CommandLanguage::Escpos, Some(MEDIA));
    let (bytes, pages) = document_to_commands(
        &document,
        &profile,
        None,
        Scale::Actual,
        None,
        Halftone::Threshold,
        2,
    )
    .unwrap();
    assert_eq!(pages, 2);
    let page = |fill: u8| {
        let mut out = vec![0x1D, b'v', b'0', 0, 5, 0, 20, 0];
        // 29 x 15 pt at 100 dpi: 40 x 21 pixels, cut to 20 rows.
        for _ in 0..20 {
            out.extend_from_slice(&[fill, fill, fill, fill, fill]);
        }
        out.extend_from_slice(&[0x1B, b'd', 3, 0x1D, b'V', 66, 0]);
        out
    };
    let mut expected = vec![0x1B, b'@'];
    for _ in 0..2 {
        expected.extend(page(0xFF));
        expected.extend(page(0x00));
    }
    assert_eq!(bytes, expected);
}

#[test]
fn document_to_zpl_and_cpcl_frames() {
    let document = Document::Image(png(&stripe(40, 20, 40), Some(3937)));
    let commands = |language| {
        document_to_commands(
            &document,
            &profile(language, Some(MEDIA)),
            None,
            Scale::Actual,
            Some(&[1..=1]),
            Halftone::Dither,
            1,
        )
        .unwrap()
        .0
    };
    // Ten F digits per row ("P" = 10), then 19 repeated rows.
    assert_eq!(
        String::from_utf8(commands(CommandLanguage::Zpl)).unwrap(),
        format!(
            "^XA^PW40^LL20^LH0,0^FO0,0^GFA,100,100,5,PF{}^FS^PQ1^XZ",
            ":".repeat(19)
        )
    );
    let cpcl = String::from_utf8(commands(CommandLanguage::Cpcl)).unwrap();
    assert_eq!(
        cpcl,
        format!(
            "! 0 100 100 20 1\r\nPAGE-WIDTH 40\r\nEG 5 20 0 0 {}\r\nFORM\r\nPRINT\r\n",
            "F".repeat(200)
        )
    );
}

#[test]
fn copies_of_multi_page_documents_are_collated() {
    // Page 1 black, page 2 white, each 40 x 20 dots; two copies.
    let document = Document::Pdf(pdf(&[(29, 15, "0 0 29 15 re f", ""), (29, 15, "", "")]));
    let commands = |language| {
        let (bytes, pages) = document_to_commands(
            &document,
            &profile(language, Some(MEDIA)),
            None,
            Scale::Actual,
            None,
            Halftone::Threshold,
            2,
        )
        .unwrap();
        assert_eq!(pages, 2);
        bytes
    };
    let collated = |page: &dyn Fn(bool) -> Vec<u8>| {
        [page(true), page(false), page(true), page(false)].concat()
    };

    let tspl = |black: bool| {
        let mut out = b"SIZE 10.2 mm,5.1 mm\r\nGAP 2 mm,0 mm\r\nDIRECTION 1\r\nREFERENCE 0,0\r\nCLS\r\nBITMAP 0,0,5,20,0,".to_vec();
        out.extend_from_slice(&[if black { 0x00 } else { 0xFF }; 100]);
        out.extend_from_slice(b"\r\nPRINT 1,1\r\n");
        out
    };
    assert_eq!(commands(CommandLanguage::Tspl), collated(&tspl));

    let zpl = |black: bool| {
        format!(
            "^XA^PW40^LL20^LH0,0^FO0,0^GFA,100,100,5,{}{}^FS^PQ1^XZ",
            if black { "PF" } else { "," },
            ":".repeat(19)
        )
        .into_bytes()
    };
    assert_eq!(commands(CommandLanguage::Zpl), collated(&zpl));

    let cpcl = |black: bool| {
        format!(
            "! 0 100 100 20 1\r\nPAGE-WIDTH 40\r\nEG 5 20 0 0 {}\r\nFORM\r\nPRINT\r\n",
            if black { "FF" } else { "00" }.repeat(100)
        )
        .into_bytes()
    };
    assert_eq!(commands(CommandLanguage::Cpcl), collated(&cpcl));
}

#[test]
fn single_pages_use_the_printer_count() {
    let document = Document::Image(png(&stripe(40, 20, 40), Some(3937)));
    let commands = |language| {
        let (bytes, pages) = document_to_commands(
            &document,
            &profile(language, Some(MEDIA)),
            None,
            Scale::Actual,
            None,
            Halftone::Threshold,
            100,
        )
        .unwrap();
        assert_eq!(pages, 1);
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let tspl = commands(CommandLanguage::Tspl);
    assert!(tspl.ends_with("\r\nPRINT 1,100\r\n") && tspl.matches("CLS").count() == 1);
    let zpl = commands(CommandLanguage::Zpl);
    assert!(zpl.ends_with("^FS^PQ100^XZ") && zpl.matches("^XA").count() == 1);
    let cpcl = commands(CommandLanguage::Cpcl);
    assert!(cpcl.starts_with("! 0 100 100 20 100\r\nPAGE-WIDTH 40\r\n"));
    assert_eq!(cpcl.matches("PRINT").count(), 1);
}

#[test]
fn renderer_panics_fail_the_job() {
    let err = super::guarded("rendering the PDF", || -> u32 { panic!("malformed") }).unwrap_err();
    assert_eq!(err.code, ErrorCode::RenderFailed);
}

#[test]
fn truncated_pdfs_never_panic() {
    let full = pdf(&[
        (72, 72, "BT /F1 24 Tf 6 12 Td (Hi) Tj ET 0 0 36 36 re f", ""),
        (72, 72, "BT /F2 36 Tf 0 0 Td (a) Tj ET", "/Rotate 90"),
    ]);
    let request = request(10.0, Some(10.0), 100);
    for end in (0..full.len()).step_by(7) {
        // Recoverable prefixes may render; the rest must fail cleanly.
        let _ = render(&Document::Pdf(full[..end].to_vec()), &request);
    }
    // Cut inside the page tree: nothing to render.
    let cut = Document::Pdf(full[..120].to_vec());
    assert_eq!(error(&cut, &request), ErrorCode::InvalidDocument);
}

#[test]
fn document_commands_need_media_and_a_language() {
    let document = Document::Image(png(&stripe(4, 4, 2), None));
    let run = |profile: &PrinterProfile| {
        document_to_commands(
            &document,
            profile,
            None,
            Scale::Actual,
            None,
            Halftone::Threshold,
            1,
        )
        .unwrap_err()
        .code
    };
    assert_eq!(
        run(&profile(CommandLanguage::Tspl, None)),
        ErrorCode::MediaRequired
    );
    assert_eq!(
        run(&profile(CommandLanguage::None, Some(MEDIA))),
        ErrorCode::UnsupportedLanguage
    );
}

#[test]
fn continuous_media_commands() {
    // 1 x 0.5 inch image on a 1 inch roll at 100 dpi: a 100 x 50 page.
    let document = Document::Image(png(&stripe(96, 48, 0), None));
    let roll = Media {
        width_mm: 25.4,
        height_mm: None,
        gap_mm: 0.0,
    };
    let (bytes, _) = document_to_commands(
        &document,
        &profile(CommandLanguage::Cpcl, Some(roll)),
        None,
        Scale::Fit,
        None,
        Halftone::Threshold,
        1,
    )
    .unwrap();
    // The blank page keeps only the 2 mm trailer: 8 rows at 100 dpi.
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.starts_with("! 0 100 100 8 1\r\nPAGE-WIDTH 100\r\nEG 13 8 0 0 "));
    assert!(text.ends_with("\r\nPRINT\r\n") && !text.contains("FORM"));
}

/// A 254 dpi profile: 10 dots per millimetre.
fn calibrated(language: CommandLanguage, media: Media, calibration: Calibration) -> PrinterProfile {
    PrinterProfile {
        language,
        dpi: 254,
        encoding: "gbk".to_owned(),
        media: Some(media),
        calibration,
    }
}

const SHEET: Media = Media {
    width_mm: 10.16,
    height_mm: Some(5.08),
    gap_mm: 2.0,
};

/// `media_bitmaps` with a thumbnail-style 40 x 20 px (4 x 2 mm) image whose
/// first 10 columns are black, at 254 dpi.
fn placed(profile: &PrinterProfile, calibrate: bool) -> Bitmap {
    let document = Document::Image(png(&stripe(40, 20, 10), Some(10_000)));
    let render = MediaRender {
        orientation: None,
        scale: Scale::Actual,
        pages: None,
        halftone: Halftone::Threshold,
        calibrate,
    };
    let mut pages = Vec::new();
    media_bitmaps(&document, profile, &render, &mut |bitmap| {
        pages.push(bitmap);
        Ok(())
    })
    .unwrap();
    assert_eq!(pages.len(), 1);
    pages.remove(0)
}

fn dot(bitmap: &Bitmap, x: u32, y: u32) -> bool {
    bitmap.bits[y as usize * bitmap.stride + x as usize / 8] & (0x80 >> (x % 8)) != 0
}

/// Whether any dot in the rectangle `x0..x1`, `y0..y1` is black.
fn any_black(bitmap: &Bitmap, x: RangeInclusive<u32>, y: RangeInclusive<u32>) -> bool {
    y.into_iter()
        .any(|y| x.clone().into_iter().any(|x| dot(bitmap, x, y)))
}

#[test]
fn calibration_shifts_the_placed_page() {
    // 102 x 51 dots of media; +1 mm (10 dots) right, +0.5 mm (5 dots) down.
    let profile = calibrated(
        CommandLanguage::Tspl,
        SHEET,
        Calibration {
            offset_x_mm: 1.0,
            offset_y_mm: 0.5,
            ..Calibration::default()
        },
    );
    let bitmap = placed(&profile, true);
    assert_eq!((bitmap.width, bitmap.height), (102, 51));
    assert!(any_black(&bitmap, 10..=19, 5..=24), "shifted content");
    assert!(
        !any_black(&bitmap, 0..=9, 0..=50),
        "nothing left of the shift"
    );
    assert!(
        !any_black(&bitmap, 0..=101, 0..=4),
        "nothing above the shift"
    );
    assert!(!any_black(&bitmap, 20..=101, 0..=50));

    // Content pushed past the right edge is cut, never an error.
    let profile = calibrated(
        CommandLanguage::Tspl,
        SHEET,
        Calibration {
            offset_x_mm: 10.0,
            ..Calibration::default()
        },
    );
    let bitmap = placed(&profile, true);
    assert!(any_black(&bitmap, 100..=101, 0..=19));
    assert!(!any_black(&bitmap, 0..=99, 0..=50));

    // Negative offsets cut from the top-left; a preview never shifts.
    let profile = calibrated(
        CommandLanguage::Tspl,
        SHEET,
        Calibration {
            offset_x_mm: -0.5,
            offset_y_mm: -0.5,
            ..Calibration::default()
        },
    );
    let shifted = placed(&profile, true);
    assert!(any_black(&shifted, 0..=4, 0..=14));
    assert!(!any_black(&shifted, 5..=101, 0..=50));
    assert!(!any_black(&shifted, 0..=101, 15..=50));
    let preview = placed(&profile, false);
    assert!(any_black(&preview, 0..=9, 0..=19));
    assert!(!any_black(&preview, 10..=101, 0..=50));
}

#[test]
fn calibration_scales_the_rendered_page() {
    // 110 % horizontal, 50 % vertical: the 10 x 20 dot black box becomes
    // 11 x 10 dots at the top-left corner.
    let profile = calibrated(
        CommandLanguage::Tspl,
        SHEET,
        Calibration {
            scale_x_percent: 110.0,
            scale_y_percent: 50.0,
            ..Calibration::default()
        },
    );
    let bitmap = placed(&profile, true);
    assert_eq!((bitmap.width, bitmap.height), (102, 51));
    assert!(any_black(&bitmap, 0..=10, 0..=8), "stretched content");
    assert!(!any_black(&bitmap, 12..=101, 0..=50), "no wider than 110 %");
    assert!(!any_black(&bitmap, 0..=101, 11..=50), "no taller than 50 %");

    // A smaller page: the content shrinks, nothing is padded.
    let profile = calibrated(
        CommandLanguage::Tspl,
        SHEET,
        Calibration {
            scale_x_percent: 90.0,
            scale_y_percent: 90.0,
            ..Calibration::default()
        },
    );
    let bitmap = placed(&profile, true);
    assert!(any_black(&bitmap, 0..=8, 0..=17));
    assert!(!any_black(&bitmap, 10..=101, 0..=50));
}

#[test]
fn calibration_rotates_the_placed_page() {
    // 102 x 51 dots; the 40 x 20 dot content sits at the top-left with its
    // black columns first, so upside down the content covers x 62..102,
    // y 31..51 and the black columns end at the right edge.
    let profile = calibrated(
        CommandLanguage::Tspl,
        SHEET,
        Calibration {
            rotate180: true,
            ..Calibration::default()
        },
    );
    let bitmap = placed(&profile, true);
    assert_eq!((bitmap.width, bitmap.height), (102, 51));
    assert!(any_black(&bitmap, 92..=101, 31..=50), "content mirrored");
    assert!(!any_black(&bitmap, 0..=91, 0..=50));
    assert!(!any_black(&bitmap, 0..=101, 0..=30));
    // The row padding (102 dots in 13 bytes) stays zero at the row ends.
    for row in bitmap.bits.chunks_exact(bitmap.stride) {
        assert_eq!(row[12] & 0b0000_0011, 0);
    }

    // Offsets apply before the rotation: +1 mm right moves the black
    // columns to x 10..20, which turn into x 82..92.
    let profile = calibrated(
        CommandLanguage::Tspl,
        SHEET,
        Calibration {
            offset_x_mm: 1.0,
            rotate180: true,
            ..Calibration::default()
        },
    );
    let bitmap = placed(&profile, true);
    assert!(any_black(&bitmap, 82..=91, 31..=50));
    assert!(!any_black(&bitmap, 0..=81, 0..=50));
    assert!(!any_black(&bitmap, 92..=101, 0..=50));
}

#[test]
fn continuous_media_trims_trailing_blank_rows() {
    // A 40 x 100 mm page (400 x 1000 dots) with content in the top 3 mm.
    let image = GrayImage::from_fn(400, 1000, |x, y| {
        Luma([if x < 100 && y < 30 { 0 } else { 255 }])
    });
    let document = Document::Image(png(&image, Some(10_000)));
    let run = |profile: &PrinterProfile| {
        let render = MediaRender {
            orientation: None,
            scale: Scale::Actual,
            pages: None,
            halftone: Halftone::Threshold,
            calibrate: true,
        };
        let mut pages = Vec::new();
        media_bitmaps(&document, profile, &render, &mut |bitmap| {
            pages.push(bitmap);
            Ok(())
        })
        .unwrap();
        pages.remove(0)
    };
    let roll = Media {
        width_mm: 40.0,
        height_mm: None,
        gap_mm: 0.0,
    };
    let plain = calibrated(CommandLanguage::Tspl, roll, Calibration::default());
    let bitmap = run(&plain);
    // Last content row 29, then the 2 mm (20 dot) trailer.
    assert_eq!((bitmap.width, bitmap.height), (400, 50));
    assert_eq!(bitmap.bits.len(), bitmap.stride * 50);

    // A vertical shift moves the content and the roll end with it.
    let profile = calibrated(
        CommandLanguage::Tspl,
        roll,
        Calibration {
            offset_y_mm: 2.0,
            ..Calibration::default()
        },
    );
    let bitmap = run(&profile);
    assert_eq!(bitmap.height, 70);
    assert!(any_black(&bitmap, 0..=99, 20..=49));
    assert!(!any_black(&bitmap, 0..=399, 0..=19));

    // Negative: content is cut at the top and the roll is shorter.
    let profile = calibrated(
        CommandLanguage::Tspl,
        roll,
        Calibration {
            offset_y_mm: -1.0,
            ..Calibration::default()
        },
    );
    let bitmap = run(&profile);
    assert_eq!(bitmap.height, 40);
    assert!(any_black(&bitmap, 0..=99, 0..=19));
    assert!(!any_black(&bitmap, 0..=399, 20..=39));

    // A fully blank page keeps only the trailer.
    let blank = Document::Image(png(&stripe(400, 1000, 0), Some(10_000)));
    let render = MediaRender {
        orientation: None,
        scale: Scale::Actual,
        pages: None,
        halftone: Halftone::Threshold,
        calibrate: true,
    };
    let mut pages = Vec::new();
    media_bitmaps(&blank, &plain, &render, &mut |bitmap| {
        pages.push(bitmap);
        Ok(())
    })
    .unwrap();
    assert_eq!(pages[0].height, 20);
}

#[test]
fn document_commands_carry_calibration() {
    // 10.16 x 5.08 mm media at 254 dpi: 102 x 51 dots; upside down, the
    // black columns at x 0..10, y 0..20 land at x 92..102, y 31..51.
    let profile = calibrated(
        CommandLanguage::Tspl,
        SHEET,
        Calibration {
            rotate180: true,
            darkness: Some(12),
            speed: Some(4),
            ..Calibration::default()
        },
    );
    let document = Document::Image(png(&stripe(40, 20, 10), Some(10_000)));
    let (bytes, pages) = document_to_commands(
        &document,
        &profile,
        None,
        Scale::Actual,
        None,
        Halftone::Threshold,
        1,
    )
    .unwrap();
    assert_eq!(pages, 1);
    let header =
        b"SIZE 10.2 mm,5.1 mm\r\nGAP 2 mm,0 mm\r\nSPEED 4\r\nDENSITY 12\r\nDIRECTION 1\r\nREFERENCE 0,0\r\nCLS\r\nBITMAP 0,0,13,51,0,";
    assert!(
        bytes.starts_with(header),
        "{}",
        String::from_utf8_lossy(&bytes[..80])
    );
    let data = &bytes[header.len()..header.len() + 13 * 51];
    // TSPL prints 0 bits: black dots are 0 bytes.
    let black = |x: usize, y: usize| data[y * 13 + x / 8] & (0x80 >> (x % 8)) == 0;
    assert!(black(92, 31) && black(101, 50));
    assert!(!black(91, 31) && !black(0, 0) && !black(101, 30));
}

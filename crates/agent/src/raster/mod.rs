//! Converts documents into printer pixels: PDF pages (pure-Rust renderer)
//! and images become grayscale rasters, which become 1-bit bitmaps for
//! label and receipt printers. Pure and platform-independent.
//!
//! Placement onto the [`TargetPage`] (pixels = mm × dpi / 25.4, rounded):
//! - `actual`: 1:1 from the top-left corner; content past the page is cut;
//! - `fit`: uniformly scaled to fit inside the page, centered;
//! - `fill`: uniformly scaled to cover the page, centered, edges cut.
//!
//! On continuous media (`height_mm: None`) the page is as tall as the
//! placed content: `actual` keeps the physical size, `fit` and `fill` scale
//! the content to the page width.
//!
//! Without an orientation, a page is rotated 90° clockwise when its
//! orientation differs from the label's (never on continuous media); with
//! one, when the page's natural orientation differs from it.
//!
//! Pages for command-language printers ([`media_bitmaps`]):
//! - continuous media: white rows after the last printed row are removed,
//!   keeping 2 mm, so a receipt laid out on a tall page feeds only what it
//!   prints;
//! - the profile's calibration, when applied (printing, not previews): the
//!   placed page is scaled by the scale percentages about its top-left
//!   corner (rendered straight at the stretched resolution, never
//!   resampled), shifted by the offsets on the media (content past an edge
//!   is cut, uncovered media stays white; on continuous media the page
//!   grows or shrinks with the vertical shift and scale), then the 1-bit
//!   page is turned 180° for `rotate180`. Offsets are relative to the
//!   content as it is read, like on native labels.

mod pdf;
mod picture;

pub use picture::picture_size_mm;

#[cfg(test)]
mod tests;

use std::ops::RangeInclusive;

use crate::document::MAX_PAGES;
use crate::encode::BitmapJob;
use crate::error::{AgentError, ErrorCode};
use crate::model::{Calibration, Halftone, Media, Orientation, PrinterProfile, Scale};
use crate::system::Document;

/// Blank paper kept below the content on continuous media.
const CONTINUOUS_TRAILER_MM: f64 = 2.0;

/// Largest raster of a single page.
const MAX_PAGE_PIXELS: u64 = 200_000_000;
/// Widest page in pixels (the PDF renderer's limit).
const MAX_PAGE_WIDTH: u32 = u16::MAX as u32;

/// One page, 8-bit luminance (255 = white) or RGB, rows top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageRaster {
    pub width: u32,
    pub height: u32,
    /// 1 (gray) or 3 (RGB).
    pub channels: u8,
    /// `width * height * channels` bytes, no row padding.
    pub data: Vec<u8>,
}

/// 1-bit image, rows top to bottom, MSB first, `1` = black dot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    /// Bytes per row: `width.div_ceil(8)`.
    pub stride: usize,
    pub bits: Vec<u8>,
}

/// The page every document page is placed on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TargetPage {
    pub width_mm: f32,
    /// `None`: continuous roll; the page height follows the scaled content.
    pub height_mm: Option<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RasterRequest {
    pub dpi_x: u16,
    pub dpi_y: u16,
    pub page: TargetPage,
    /// `None`: each page keeps its natural orientation, rotated to best fit
    /// the target page.
    pub orientation: Option<Orientation>,
    pub scale: Scale,
    /// 1-based, sorted, non-overlapping. `None`: every page.
    pub pages: Option<Vec<RangeInclusive<u32>>>,
    /// RGB output instead of gray.
    pub color: bool,
}

/// Renders the selected pages one at a time (memory stays bounded) and
/// returns the number of pages rendered.
///
/// Pages beyond the document's end are skipped; a selection left empty
/// fails with `invalid_page_range`. Images are one page, sized from their
/// embedded density (else 96 dpi) after EXIF orientation. A page raster is
/// at most 200 megapixels and 65535 pixels wide.
///
/// Errors: `invalid_document`, `invalid_page_range`, `too_many_pages`,
/// `render_failed`, or whatever `on_page` returns.
pub fn render_pages(
    document: &Document,
    request: &RasterRequest,
    on_page: &mut dyn FnMut(PageRaster) -> Result<(), AgentError>,
) -> Result<u32, AgentError> {
    render_adjusted(document, request, &Adjust::IDENTITY, on_page)
}

fn render_adjusted(
    document: &Document,
    request: &RasterRequest,
    adjust: &Adjust,
    on_page: &mut dyn FnMut(PageRaster) -> Result<(), AgentError>,
) -> Result<u32, AgentError> {
    match document {
        Document::Pdf(data) => pdf::render(data, request, adjust, on_page),
        Document::Image(data) => picture::render(data, request, adjust, on_page),
    }
}

/// How a document is put on a command-language printer's media.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaRender<'a> {
    pub orientation: Option<Orientation>,
    pub scale: Scale,
    /// 1-based, sorted, non-overlapping. `None`: every page.
    pub pages: Option<&'a [RangeInclusive<u32>]>,
    pub halftone: Halftone,
    /// Apply the profile's calibration: true when printing, false for
    /// previews.
    pub calibrate: bool,
}

/// The 1-bit pages a command-language printer receives for `document`,
/// one at a time: placed on the profile's media at its dpi, trimmed on
/// continuous media and calibrated when asked (see the module docs).
/// Returns the number of pages.
///
/// Errors: `media_required` (profile without media), plus those of
/// [`render_pages`] and `on_page`.
pub fn media_bitmaps(
    document: &Document,
    profile: &PrinterProfile,
    render: &MediaRender<'_>,
    on_page: &mut dyn FnMut(Bitmap) -> Result<(), AgentError>,
) -> Result<u32, AgentError> {
    let media = required_media(profile)?;
    let calibration = if render.calibrate {
        profile.calibration
    } else {
        Calibration::default()
    };
    let request = RasterRequest {
        dpi_x: profile.dpi,
        dpi_y: profile.dpi,
        page: TargetPage {
            width_mm: media.width_mm,
            height_mm: media.height_mm,
        },
        orientation: render.orientation,
        scale: render.scale,
        pages: render.pages.map(<[_]>::to_vec),
        color: false,
    };
    let adjust = Adjust::new(&calibration, profile.dpi);
    let trailer = (media.height_mm.is_none())
        .then(|| (CONTINUOUS_TRAILER_MM * f64::from(profile.dpi) / 25.4).round() as u32);
    render_adjusted(document, &request, &adjust, &mut |page| {
        let mut bitmap = to_bitmap(&page, render.halftone);
        drop(page);
        if let Some(trailer) = trailer {
            trim_bottom(&mut bitmap, trailer);
        }
        if calibration.rotate180 {
            rotate180(&mut bitmap);
        }
        on_page(bitmap)
    })
}

fn required_media(profile: &PrinterProfile) -> Result<&Media, AgentError> {
    profile.media.as_ref().ok_or_else(|| {
        AgentError::new(
            ErrorCode::MediaRequired,
            "set the loaded label or receipt size in the printer profile to print documents",
        )
    })
}

/// Removes white rows after the last row with a black dot, keeping
/// `trailer` of them (fewer when the page has fewer); a blank page keeps
/// `trailer` rows, at least one.
fn trim_bottom(bitmap: &mut Bitmap, trailer: u32) {
    let content = match bitmap.stride {
        0 => 0,
        stride => bitmap
            .bits
            .rchunks_exact(stride)
            .position(|row| row.iter().any(|&byte| byte != 0))
            .map_or(0, |blank| bitmap.height - blank as u32),
    };
    let height = content.saturating_add(trailer).max(1).min(bitmap.height);
    bitmap.height = height;
    bitmap.bits.truncate(bitmap.stride * height as usize);
}

/// Turns a 1-bit page by 180°, keeping the row padding at the row ends.
fn rotate180(bitmap: &mut Bitmap) {
    let stride = bitmap.stride;
    // Reversing all bytes reverses the rows and the bytes within each row;
    // reversing the bits of each byte completes the mirror.
    bitmap.bits.reverse();
    for byte in &mut bitmap.bits {
        *byte = byte.reverse_bits();
    }
    // The padding bits (zero) now lead each row; shift them to its end.
    let pad = (stride * 8).saturating_sub(bitmap.width as usize) as u32;
    if pad == 0 {
        return;
    }
    for row in bitmap.bits.chunks_exact_mut(stride) {
        for index in 0..stride {
            let next = row.get(index + 1).copied().unwrap_or(0);
            row[index] = (row[index] << pad) | (next >> (8 - pad));
        }
    }
}

/// Calibration of a placement: a stretch about the page's top-left corner
/// (factors) and a shift in target pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Adjust {
    stretch_x: f64,
    stretch_y: f64,
    shift_x: f64,
    shift_y: f64,
}

impl Adjust {
    const IDENTITY: Self = Self {
        stretch_x: 1.0,
        stretch_y: 1.0,
        shift_x: 0.0,
        shift_y: 0.0,
    };

    fn new(calibration: &Calibration, dpi: u16) -> Self {
        let pixels_per_mm = f64::from(dpi) / 25.4;
        Self {
            stretch_x: f64::from(calibration.scale_x_percent) / 100.0,
            stretch_y: f64::from(calibration.scale_y_percent) / 100.0,
            // Whole dots, like native labels.
            shift_x: (f64::from(calibration.offset_x_mm) * pixels_per_mm).round(),
            shift_y: (f64::from(calibration.offset_y_mm) * pixels_per_mm).round(),
        }
    }
}

/// Gray or RGB raster to 1-bit.
///
/// RGB is reduced to luminance with Rec. 601 weights. `Threshold` prints
/// luminance below 128; `Dither` diffuses the error with Floyd–Steinberg.
/// Padding bits at the end of each row are `0`.
pub fn to_bitmap(page: &PageRaster, halftone: Halftone) -> Bitmap {
    let width = page.width as usize;
    let height = page.height as usize;
    let stride = width.div_ceil(8);
    let mut bits = vec![0u8; stride * height];
    let channels = usize::from(page.channels.max(1));
    let row_luma = |y: usize, x: usize| -> u8 {
        let index = (y * width + x) * channels;
        match &page.data[index..index + channels] {
            [r, g, b] => luma(*r, *g, *b),
            pixel => pixel[0],
        }
    };
    match halftone {
        Halftone::Threshold => {
            for y in 0..height {
                let row = &mut bits[y * stride..(y + 1) * stride];
                for x in 0..width {
                    if row_luma(y, x) < 128 {
                        row[x / 8] |= 0x80 >> (x % 8);
                    }
                }
            }
        }
        Halftone::Dither => {
            // Error carried into the current and the next row, offset by
            // one so the left neighbour of column 0 is index 0.
            let mut current = vec![0i32; width + 2];
            let mut next = vec![0i32; width + 2];
            for y in 0..height {
                let row = &mut bits[y * stride..(y + 1) * stride];
                for x in 0..width {
                    let value = i32::from(row_luma(y, x)) + current[x + 1];
                    let error = if value < 128 {
                        row[x / 8] |= 0x80 >> (x % 8);
                        value
                    } else {
                        value - 255
                    };
                    // 7/16 right, 3/16 below left, 5/16 below, rest below
                    // right: the error is conserved exactly.
                    let right = error * 7 / 16;
                    let below_left = error * 3 / 16;
                    let below = error * 5 / 16;
                    current[x + 2] += right;
                    next[x] += below_left;
                    next[x + 1] += below;
                    next[x + 2] += error - right - below_left - below;
                }
                std::mem::swap(&mut current, &mut next);
                next.fill(0);
            }
        }
    }
    Bitmap {
        width: page.width,
        height: page.height,
        stride,
        bits,
    }
}

/// Full pipeline for printers fed with command-language bytes: renders the
/// document onto the profile's media, converts to 1-bit, applies the
/// profile's calibration (scale, offsets, 180° turn, darkness, speed) and
/// encodes every page in the profile's language; continuous media keep
/// only the printed rows plus 2 mm. Returns the bytes and the page count.
///
/// Copies are collated: page 1..n is sent once per copy. A single page uses
/// the printer's own count where the language has one (TSPL, ZPL, CPCL).
///
/// Errors: `media_required` (profile without media), `unsupported_language`
/// (`CommandLanguage::None`), plus those of [`render_pages`].
pub fn document_to_commands(
    document: &Document,
    profile: &PrinterProfile,
    orientation: Option<Orientation>,
    scale: Scale,
    pages: Option<&[RangeInclusive<u32>]>,
    halftone: Halftone,
    copies: u16,
) -> Result<(Vec<u8>, u32), AgentError> {
    let media = required_media(profile)?;
    let mut job = BitmapJob::new(
        profile.language,
        profile.dpi,
        media,
        &profile.calibration,
        copies,
    )?;
    let render = MediaRender {
        orientation,
        scale,
        pages,
        halftone,
        calibrate: true,
    };
    let count = media_bitmaps(document, profile, &render, &mut |bitmap| job.page(&bitmap))?;
    Ok((job.finish(), count))
}

/// Runs third-party decoding or rendering code, turning a panic on a
/// malformed document into `render_failed` so only the job fails. The
/// closures own or only read their state; a panic leaves nothing half
/// updated that is used afterwards.
fn guarded<T>(what: &str, work: impl FnOnce() -> T) -> Result<T, AgentError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).map_err(|panic| {
        let detail = panic
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        tracing::warn!(%detail, "{what} panicked");
        render_failed(format!("{what} failed on malformed content"))
    })
}

/// Rec. 601 luminance, rounded.
fn luma(r: u8, g: u8, b: u8) -> u8 {
    ((299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b) + 500) / 1000) as u8
}

/// Expands the 1-based page selection of a document with `count` pages.
pub(crate) fn select_pages(
    count: u32,
    ranges: Option<&[RangeInclusive<u32>]>,
) -> Result<Vec<u32>, AgentError> {
    let Some(ranges) = ranges else {
        if count > MAX_PAGES {
            return Err(too_many_pages(format!(
                "the document has {count} pages; at most {MAX_PAGES} can be printed at once"
            )));
        }
        return Ok((1..=count).collect());
    };
    let mut previous_end = 0;
    let mut selected = 0u64;
    for range in ranges {
        let (start, end) = (*range.start(), *range.end());
        if start == 0 || start > end || start <= previous_end {
            return Err(invalid_page_range(
                "page ranges must be 1-based, ascending and non-overlapping",
            ));
        }
        previous_end = end;
        if start <= count {
            selected += u64::from(end.min(count) - start) + 1;
        }
    }
    if selected == 0 {
        return Err(invalid_page_range(format!(
            "no selected page exists; the document has {count} page{}",
            if count == 1 { "" } else { "s" }
        )));
    }
    if selected > u64::from(MAX_PAGES) {
        return Err(too_many_pages(format!(
            "at most {MAX_PAGES} pages can be selected"
        )));
    }
    Ok(ranges
        .iter()
        .filter(|range| *range.start() <= count)
        .flat_map(|range| *range.start()..=(*range.end()).min(count))
        .collect())
}

/// Where one source page lands on the target page.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Placement {
    /// Target page size in pixels.
    width: u32,
    height: u32,
    /// The content is turned 90° clockwise before scaling.
    rotate: bool,
    /// Target pixels per millimetre of (rotated) content, per axis.
    scale_x: f64,
    scale_y: f64,
    /// Top-left corner of the content on the page in pixels; negative
    /// values cut the content.
    left: f64,
    top: f64,
}

impl Placement {
    fn pixels(&self) -> usize {
        self.width as usize * self.height as usize
    }
}

/// Places content of `width_mm` x `height_mm` (natural orientation), then
/// applies `adjust` to the placed page.
///
/// Errors: `render_failed` for unusable sizes or pages above the pixel caps.
fn place(
    width_mm: f64,
    height_mm: f64,
    request: &RasterRequest,
    adjust: &Adjust,
) -> Result<Placement, AgentError> {
    let page = request.page;
    let page_width_mm = f64::from(page.width_mm);
    let page_height_mm = page.height_mm.map(f64::from);
    let usable = |mm: f64| mm.is_finite() && mm > 0.0;
    if !usable(width_mm) || !usable(height_mm) {
        return Err(render_failed("the page has no usable size"));
    }
    if request.dpi_x == 0
        || request.dpi_y == 0
        || !usable(page_width_mm)
        || page_height_mm.is_some_and(|mm| !usable(mm))
    {
        return Err(render_failed("the target page or resolution is not usable"));
    }

    let content_landscape = width_mm > height_mm;
    let rotate = match request.orientation {
        Some(Orientation::Landscape) => !content_landscape,
        Some(Orientation::Portrait) => content_landscape,
        None => page_height_mm.is_some_and(|page_height_mm| {
            (content_landscape && page_height_mm > page_width_mm)
                || (height_mm > width_mm && page_width_mm > page_height_mm)
        }),
    };
    let (content_width_mm, content_height_mm) = if rotate {
        (height_mm, width_mm)
    } else {
        (width_mm, height_mm)
    };

    let pixels_per_mm_x = f64::from(request.dpi_x) / 25.4;
    let pixels_per_mm_y = f64::from(request.dpi_y) / 25.4;
    let content_width = content_width_mm * pixels_per_mm_x;
    let content_height = content_height_mm * pixels_per_mm_y;
    let page_width = (page_width_mm * pixels_per_mm_x).round();
    let (factor, page_height) = match page_height_mm {
        Some(page_height_mm) => {
            let page_height = (page_height_mm * pixels_per_mm_y).round();
            let factor = match request.scale {
                Scale::Actual => 1.0,
                Scale::Fit => (page_width / content_width).min(page_height / content_height),
                Scale::Fill => (page_width / content_width).max(page_height / content_height),
            };
            (factor, page_height)
        }
        None => {
            let factor = match request.scale {
                Scale::Actual => 1.0,
                Scale::Fit | Scale::Fill => page_width / content_width,
            };
            // The roll follows the stretched and shifted content.
            let height = content_height * factor * adjust.stretch_y + adjust.shift_y;
            (factor, height.round().max(1.0))
        }
    };
    let placed_height = content_height * factor * adjust.stretch_y;
    if !(1.0..=f64::from(MAX_PAGE_WIDTH)).contains(&page_width)
        || !(1.0..=MAX_PAGE_PIXELS as f64).contains(&page_height)
        || page_width * page_height > MAX_PAGE_PIXELS as f64
    {
        return Err(render_failed(format!(
            "the page would be {page_width} x {page_height} pixels; at most {MAX_PAGE_WIDTH} pixels wide and {} megapixels are supported",
            MAX_PAGE_PIXELS / 1_000_000
        )));
    }
    // Centred placements before the calibration, which stretches about the
    // page's top-left corner and then shifts.
    let (left, top) = match request.scale {
        Scale::Actual => (0.0, 0.0),
        Scale::Fit | Scale::Fill => (
            (page_width - content_width * factor) / 2.0,
            match page_height_mm {
                Some(_) => (page_height - content_height * factor) / 2.0 * adjust.stretch_y,
                // Centres the rounding of the roll length.
                None => (page_height - placed_height - adjust.shift_y) / 2.0,
            },
        ),
    };
    Ok(Placement {
        // Bounded by the checks above.
        width: page_width as u32,
        height: page_height as u32,
        rotate,
        scale_x: pixels_per_mm_x * factor * adjust.stretch_x,
        scale_y: pixels_per_mm_y * factor * adjust.stretch_y,
        left: left * adjust.stretch_x + adjust.shift_x,
        top: top + adjust.shift_y,
    })
}

fn invalid_document(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::InvalidDocument, message)
}

fn invalid_page_range(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::InvalidPageRange, message)
}

fn too_many_pages(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::TooManyPages, message)
}

fn render_failed(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::RenderFailed, message)
}

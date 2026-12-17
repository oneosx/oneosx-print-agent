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

mod pdf;
mod picture;

#[cfg(test)]
mod tests;

use std::ops::RangeInclusive;

use crate::document::MAX_PAGES;
use crate::encode::BitmapJob;
use crate::error::{AgentError, ErrorCode};
use crate::model::{Halftone, Orientation, PrinterProfile, Scale};
use crate::system::Document;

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
    match document {
        Document::Pdf(data) => pdf::render(data, request, on_page),
        Document::Image(data) => picture::render(data, request, on_page),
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
/// document onto the profile's media, converts to 1-bit and encodes every
/// page in the profile's language. Returns the bytes and the page count.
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
    let media = profile.media.as_ref().ok_or_else(|| {
        AgentError::new(
            ErrorCode::MediaRequired,
            "set the loaded label or receipt size in the printer profile to print documents",
        )
    })?;
    let mut job = BitmapJob::new(profile.language, profile.dpi, media, copies)?;
    let request = RasterRequest {
        dpi_x: profile.dpi,
        dpi_y: profile.dpi,
        page: TargetPage {
            width_mm: media.width_mm,
            height_mm: media.height_mm,
        },
        orientation,
        scale,
        pages: pages.map(<[_]>::to_vec),
        color: false,
    };
    let count = render_pages(document, &request, &mut |page| {
        job.page(&to_bitmap(&page, halftone))
    })?;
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
fn select_pages(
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

/// Places content of `width_mm` x `height_mm` (natural orientation).
///
/// Errors: `render_failed` for unusable sizes or pages above the pixel caps.
fn place(width_mm: f64, height_mm: f64, request: &RasterRequest) -> Result<Placement, AgentError> {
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
            (factor, (content_height * factor).round().max(1.0))
        }
    };
    if !(1.0..=f64::from(MAX_PAGE_WIDTH)).contains(&page_width)
        || !(1.0..=MAX_PAGE_PIXELS as f64).contains(&page_height)
        || page_width * page_height > MAX_PAGE_PIXELS as f64
    {
        return Err(render_failed(format!(
            "the page would be {page_width} x {page_height} pixels; at most {MAX_PAGE_WIDTH} pixels wide and {} megapixels are supported",
            MAX_PAGE_PIXELS / 1_000_000
        )));
    }
    let (left, top) = match request.scale {
        Scale::Actual => (0.0, 0.0),
        Scale::Fit | Scale::Fill => (
            (page_width - content_width * factor) / 2.0,
            (page_height - content_height * factor) / 2.0,
        ),
    };
    Ok(Placement {
        // Bounded by the checks above.
        width: page_width as u32,
        height: page_height as u32,
        rotate,
        scale_x: pixels_per_mm_x * factor,
        scale_y: pixels_per_mm_y * factor,
        left,
        top,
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

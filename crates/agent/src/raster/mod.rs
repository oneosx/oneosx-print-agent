//! Converts documents into printer pixels: PDF pages (pure-Rust renderer)
//! and images become grayscale rasters, which become 1-bit bitmaps for
//! label and receipt printers. Pure and platform-independent.

use std::ops::RangeInclusive;

use crate::error::AgentError;
use crate::model::{Halftone, Orientation, PrinterProfile, Scale};
use crate::system::Document;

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
/// Errors: `invalid_document`, `invalid_page_range`, `too_many_pages`,
/// `render_failed`, or whatever `on_page` returns.
pub fn render_pages(
    document: &Document,
    request: &RasterRequest,
    on_page: &mut dyn FnMut(PageRaster) -> Result<(), AgentError>,
) -> Result<u32, AgentError> {
    let _ = (document, request, on_page);
    todo!("implemented by the raster slice")
}

/// Gray or RGB raster to 1-bit.
pub fn to_bitmap(page: &PageRaster, halftone: Halftone) -> Bitmap {
    let _ = (page, halftone);
    todo!("implemented by the raster slice")
}

/// Full pipeline for printers fed with command-language bytes: renders the
/// document onto the profile's media, converts to 1-bit and encodes every
/// page in the profile's language. Returns the bytes and the page count.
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
    let _ = (
        document,
        profile,
        orientation,
        scale,
        pages,
        halftone,
        copies,
    );
    todo!("implemented by the raster slice")
}

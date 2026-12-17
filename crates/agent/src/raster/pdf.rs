//! PDF pages rendered with `hayro` (pure Rust), straight onto the target
//! page at the requested resolution, so nothing is resampled twice.

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_interpret::util::TransformExt as _;
use hayro::hayro_syntax::page::Page;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings, render_into};

use super::{
    Adjust, PageRaster, RasterRequest, guarded, invalid_document, luma, place, render_failed,
};
use crate::error::AgentError;

/// Millimetres per PDF point.
const MM_PER_POINT: f64 = 25.4 / 72.0;
/// Pixels rendered at once; taller pages are rendered in bands so the RGBA
/// scratch buffer stays at 64 MiB.
const BAND_PIXELS: u32 = 1 << 24;

pub(super) fn render(
    data: &[u8],
    request: &RasterRequest,
    adjust: &Adjust,
    on_page: &mut dyn FnMut(PageRaster) -> Result<(), AgentError>,
) -> Result<u32, AgentError> {
    let pdf = guarded("reading the PDF", || Pdf::new(data.to_vec()))?.map_err(|err| match err {
        LoadPdfError::Decryption(_) => {
            invalid_document("the PDF is encrypted; remove the password and try again")
        }
        LoadPdfError::Invalid => invalid_document("the PDF data cannot be read"),
    })?;
    let pages = guarded("reading the PDF", || pdf.pages())?;
    let count = u32::try_from(pages.len()).unwrap_or(u32::MAX);
    if count == 0 {
        return Err(invalid_document("the PDF has no pages"));
    }
    let selected = super::select_pages(count, request.pages.as_deref())?;

    let mut renderer = Renderer {
        cache: RenderCache::new(),
        interpreter: InterpreterSettings::default(),
        settings: RenderSettings::default(),
        context: RenderContext::new(1, 1),
        pixmap: Pixmap::new(1, 1),
        resources: Resources::default(),
    };
    for &number in &selected {
        let page = pages
            .get(number as usize - 1)
            .ok_or_else(|| render_failed(format!("PDF page {number} cannot be read")))?;
        // After a panic the renderer is dropped unused: the job fails.
        let raster = guarded("rendering the PDF", || renderer.page(page, request, adjust))??;
        on_page(raster)?;
    }
    Ok(selected.len() as u32)
}

/// Rendering state reused across the pages of one document.
struct Renderer<'a> {
    cache: RenderCache<'a>,
    interpreter: InterpreterSettings,
    settings: RenderSettings,
    context: RenderContext,
    pixmap: Pixmap,
    resources: Resources,
}

impl<'a> Renderer<'a> {
    fn page(
        &mut self,
        page: &'a Page<'a>,
        request: &RasterRequest,
        adjust: &Adjust,
    ) -> Result<PageRaster, AgentError> {
        let (width_pt, height_pt) = page.render_dimensions();
        let (width_pt, height_pt) = (f64::from(width_pt), f64::from(height_pt));
        let placement = place(
            width_pt * MM_PER_POINT,
            height_pt * MM_PER_POINT,
            request,
            adjust,
        )?;

        // Natural page (points, top-left origin) -> rotated -> page pixels.
        let rotation = if placement.rotate {
            Affine::new([0.0, 1.0, -1.0, 0.0, height_pt, 0.0])
        } else {
            Affine::IDENTITY
        };
        let content = Affine::scale_non_uniform(
            placement.scale_x * MM_PER_POINT,
            placement.scale_y * MM_PER_POINT,
        ) * rotation
            * page.initial_transform(true).to_kurbo();

        let channels: usize = if request.color { 3 } else { 1 };
        let width = placement.width;
        let mut raster = PageRaster {
            width,
            height: placement.height,
            channels: channels as u8,
            data: Vec::with_capacity(placement.pixels() * channels),
        };
        let band_rows = (BAND_PIXELS / width).clamp(1, u32::from(u16::MAX));
        let mut band_top = 0;
        while band_top < placement.height {
            let rows = band_rows.min(placement.height - band_top);
            // `place` keeps the width within u16 and `band_rows` the rows.
            let (band_width, band_height) = (width as u16, rows as u16);
            self.context.reset_and_resize(band_width, band_height);
            let transform =
                Affine::translate((placement.left, placement.top - f64::from(band_top))) * content;
            render_into(
                page,
                &self.cache,
                &self.interpreter,
                &self.settings,
                &mut self.context,
                transform,
            );
            self.context.flush();
            self.pixmap.resize(band_width, band_height);
            self.context.render_with(
                &mut self.pixmap,
                &mut self.resources,
                RasterizerSettings {
                    target_init: TargetInit::Clear(WHITE),
                    ..RasterizerSettings::default()
                },
            );
            append_pixels(
                &mut raster.data,
                self.pixmap.data_as_u8_slice(),
                request.color,
            );
            band_top += rows;
        }
        Ok(raster)
    }
}

/// Appends premultiplied RGBA pixels composited onto white as gray or RGB.
fn append_pixels(out: &mut Vec<u8>, rgba: &[u8], color: bool) {
    for pixel in rgba.as_chunks::<4>().0 {
        // Premultiplied: over white adds the uncovered share of white.
        let white = 255 - pixel[3];
        let [r, g, b] = [pixel[0], pixel[1], pixel[2]].map(|c| c.saturating_add(white));
        if color {
            out.extend_from_slice(&[r, g, b]);
        } else {
            out.push(luma(r, g, b));
        }
    }
}

//! Page images of a job without printing it, and the page-1 thumbnails kept
//! for finished jobs.
//!
//! A preview validates a job exactly like submitting it (printer, options,
//! template binding, HTML rendering) and never queues anything:
//! - printers fed with command-language bytes get the exact 1-bit pages at
//!   the profile's resolution, placed on their media like printing, without
//!   the calibration (`exact: true`);
//! - every other printer gets the pages as the driver would lay them out:
//!   gray, or color when the job or the printer is color, at 150 dpi and at
//!   most 4 megapixels per page (`exact: false`);
//! - printers of another computer's agent get that agent's preview.

use std::ops::RangeInclusive;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use image::ImageEncoder as _;
use serde::{Deserialize, Serialize};

use crate::agent::Inner;
use crate::document::{self, PreparedDocument};
use crate::error::{AgentError, ErrorCode};
use crate::job::{self, JobContent, JobRequest};
use crate::model::{ColorMode, Halftone, PrinterProfile};
use crate::peer::{self, Forward};
use crate::printers::{self, NetworkProtocol, Target};
use crate::raster::{self, Bitmap, MediaRender, PageRaster, RasterRequest, TargetPage};
use crate::system::{Document, DocumentSettings};

/// Default and limits of `maxPages`.
const DEFAULT_MAX_PAGES: u8 = 10;
const MAX_MAX_PAGES: u8 = 50;
/// Resolution of previews that are not the exact printer pages.
const PREVIEW_DPI: u16 = 150;
/// Largest preview page.
const MAX_PREVIEW_PIXELS: u64 = 4_000_000;
/// Longest side of a thumbnail.
const THUMBNAIL_SIDE: u32 = 320;

/// Page images of a job that was not printed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub pages: Vec<PreviewPage>,
    /// Pages the job would print per copy; may exceed `pages`.
    pub total_pages: u32,
    /// Resolution of the images.
    pub dpi: u16,
    /// The images are exactly the 1-bit pages a command-language printer
    /// receives.
    pub exact: bool,
}

/// One preview page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewPage {
    pub width_px: u32,
    pub height_px: u32,
    pub width_mm: f32,
    pub height_mm: f32,
    /// Base64 PNG.
    pub png: String,
}

fn render_failed(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::RenderFailed, message)
}

/// Physical size of a pixel count at `dpi`, in millimetres.
fn mm(px: u32, dpi: u16) -> f32 {
    (f64::from(px) * 25.4 / f64::from(dpi.max(1))) as f32
}

impl Inner {
    /// Previews `request` without printing it. Blocking work (HTML
    /// rendering, rasterizing) runs on the blocking pool.
    pub(crate) async fn preview(
        self: &Arc<Self>,
        request: JobRequest,
        max_pages: Option<u8>,
    ) -> Result<Preview, AgentError> {
        let max_pages = max_pages.unwrap_or(DEFAULT_MAX_PAGES);
        if !(1..=MAX_MAX_PAGES).contains(&max_pages) {
            return Err(AgentError::new(
                ErrorCode::BadRequest,
                format!("maxPages must be 1..={MAX_MAX_PAGES}, got {max_pages}"),
            ));
        }
        let inner = Arc::clone(self);
        tokio::task::spawn_blocking(move || inner.preview_blocking(request, max_pages))
            .await
            .map_err(|err| {
                AgentError::new(ErrorCode::Internal, format!("preview task failed: {err}"))
            })?
    }

    fn preview_blocking(&self, request: JobRequest, max_pages: u8) -> Result<Preview, AgentError> {
        let request = job::validate(request)?;
        if !matches!(
            request.content,
            JobContent::Pdf { .. }
                | JobContent::Image { .. }
                | JobContent::Html { .. }
                | JobContent::Template { .. }
        ) {
            return Err(AgentError::new(
                ErrorCode::PreviewUnavailable,
                "raw, text and label jobs have no page images",
            ));
        }
        let printer = self.resolve_printer(request.printer.as_deref())?;
        if printer.protocol == Some(NetworkProtocol::Agent) {
            let Some(Target::Agent(target)) = self.printer_target(&printer.id) else {
                return Err(AgentError::new(
                    ErrorCode::PrinterNotFound,
                    "the printer was removed",
                ));
            };
            let forward = Forward {
                content: request.content,
                copies: request.copies,
                options: request.options,
            };
            return peer::preview(&target, &request.document_name, &forward, max_pages);
        }
        let raw = matches!(
            printer.protocol,
            Some(NetworkProtocol::Raw | NetworkProtocol::Bluetooth)
        );
        if raw && let Some(err) = printers::raw_document_error(&printer.profile) {
            return Err(err);
        }
        let capabilities = self.capabilities(&printer.id)?;
        if !capabilities.documents {
            return Err(AgentError::new(
                ErrorCode::DocumentsNotSupported,
                format!("{} does not accept document jobs", printer.name),
            ));
        }
        let raster_dpi = raw.then_some(printer.profile.dpi);
        let prepared = document::prepare(
            request.content,
            request.options,
            &capabilities,
            request.copies,
            raster_dpi,
        )?;
        let (document, settings, halftone) = match prepared {
            PreparedDocument::Document {
                document,
                settings,
                halftone,
            } => (document, settings, halftone),
            PreparedDocument::Html {
                html,
                page,
                settings,
                halftone,
                chrome,
                continuous,
                pad_mm,
            } => {
                let pdf = document::render_html(
                    self.html.as_deref(),
                    &html,
                    page,
                    chrome.as_ref(),
                    continuous,
                    pad_mm,
                )?;
                (Document::Pdf(pdf), settings, halftone)
            }
        };
        if raw {
            exact_preview(&document, &printer.profile, &settings, halftone, max_pages)
        } else {
            rendered_preview(&document, &settings, &capabilities, max_pages)
        }
    }
}

/// The selected 1-based page numbers of a document, in order.
fn selected_pages(
    document: &Document,
    settings: &DocumentSettings,
) -> Result<Vec<u32>, AgentError> {
    let count = match document {
        Document::Image(_) => 1,
        Document::Pdf(bytes) => crate::pdf_post::page_count(bytes)?,
    };
    raster::select_pages(count, settings.pages.as_deref())
}

/// The first `max_pages` pages of `selection` as ranges.
fn shown_ranges(selection: &[u32], max_pages: u8) -> Vec<RangeInclusive<u32>> {
    let mut ranges: Vec<RangeInclusive<u32>> = Vec::new();
    for &page in selection.iter().take(usize::from(max_pages)) {
        match ranges.last_mut() {
            Some(range) if *range.end() + 1 == page => *range = *range.start()..=page,
            _ => ranges.push(page..=page),
        }
    }
    ranges
}

/// The exact 1-bit pages a command-language printer receives, without the
/// calibration.
fn exact_preview(
    document: &Document,
    profile: &PrinterProfile,
    settings: &DocumentSettings,
    halftone: Halftone,
    max_pages: u8,
) -> Result<Preview, AgentError> {
    let selection = selected_pages(document, settings)?;
    let shown = shown_ranges(&selection, max_pages);
    let dpi = profile.dpi;
    let render = MediaRender {
        orientation: settings.orientation,
        scale: settings.scale,
        pages: Some(&shown),
        halftone,
        calibrate: false,
    };
    let mut pages = Vec::new();
    raster::media_bitmaps(document, profile, &render, &mut |bitmap| {
        pages.push(bitmap_page(&bitmap, dpi)?);
        Ok(())
    })?;
    Ok(Preview {
        pages,
        total_pages: selection.len() as u32,
        dpi,
        exact: true,
    })
}

/// Gray (or color) pages on the resolved paper at 150 dpi, at most 4
/// megapixels each.
fn rendered_preview(
    document: &Document,
    settings: &DocumentSettings,
    capabilities: &crate::model::Capabilities,
    max_pages: u8,
) -> Result<Preview, AgentError> {
    let selection = selected_pages(document, settings)?;
    let shown = shown_ranges(&selection, max_pages);
    let target = document::preview_page(settings, capabilities);
    let color = settings.color == Some(ColorMode::Color)
        || (settings.color.is_none() && capabilities.color);
    let request = |dpi: u16| RasterRequest {
        dpi_x: dpi,
        dpi_y: dpi,
        page: target,
        orientation: None,
        scale: settings.scale,
        pages: Some(shown.clone()),
        color,
    };
    let mut dpi = match target.height_mm {
        Some(height_mm) => fit_dpi(f64::from(target.width_mm), f64::from(height_mm)),
        // A roll's length is only known once the pages are rendered.
        None => PREVIEW_DPI,
    };
    let mut rasters = Vec::new();
    loop {
        rasters.clear();
        raster::render_pages(document, &request(dpi), &mut |page| {
            rasters.push(page);
            Ok(())
        })?;
        let largest = rasters
            .iter()
            .map(|page| u64::from(page.width) * u64::from(page.height))
            .max()
            .unwrap_or(0);
        if largest <= MAX_PREVIEW_PIXELS || dpi <= 1 {
            break;
        }
        let scaled = f64::from(dpi) * (MAX_PREVIEW_PIXELS as f64 / largest as f64).sqrt();
        let next = (scaled.floor() as u16).clamp(1, dpi - 1);
        dpi = next;
    }
    let pages = rasters
        .iter()
        .map(|raster| raster_page(raster, dpi))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Preview {
        pages,
        total_pages: selection.len() as u32,
        dpi,
        exact: false,
    })
}

/// The highest resolution up to 150 dpi that keeps a `width_mm` x
/// `height_mm` page within 4 megapixels.
fn fit_dpi(width_mm: f64, height_mm: f64) -> u16 {
    let mut dpi = PREVIEW_DPI;
    while dpi > 1 {
        let width = (width_mm * f64::from(dpi) / 25.4).round();
        let height = (height_mm * f64::from(dpi) / 25.4).round();
        if (width * height) as u64 <= MAX_PREVIEW_PIXELS {
            break;
        }
        dpi -= 1;
    }
    dpi
}

fn bitmap_page(bitmap: &Bitmap, dpi: u16) -> Result<PreviewPage, AgentError> {
    Ok(PreviewPage {
        width_px: bitmap.width,
        height_px: bitmap.height,
        width_mm: mm(bitmap.width, dpi),
        height_mm: mm(bitmap.height, dpi),
        png: STANDARD.encode(encode_bitmap_png(bitmap)?),
    })
}

fn raster_page(raster: &PageRaster, dpi: u16) -> Result<PreviewPage, AgentError> {
    Ok(PreviewPage {
        width_px: raster.width,
        height_px: raster.height,
        width_mm: mm(raster.width, dpi),
        height_mm: mm(raster.height, dpi),
        png: STANDARD.encode(encode_raster_png(raster)?),
    })
}

/// PNG of a gray or RGB raster.
fn encode_raster_png(raster: &PageRaster) -> Result<Vec<u8>, AgentError> {
    let color = match raster.channels {
        3 => image::ExtendedColorType::Rgb8,
        _ => image::ExtendedColorType::L8,
    };
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(&raster.data, raster.width, raster.height, color)
        .map_err(|err| render_failed(format!("cannot encode the preview: {err}")))?;
    Ok(out)
}

/// PNG of a 1-bit page, as 1-bit grayscale: a set bit is a black dot.
fn encode_bitmap_png(bitmap: &Bitmap) -> Result<Vec<u8>, AgentError> {
    if bitmap.stride == 0 || bitmap.bits.len() < bitmap.stride * bitmap.height as usize {
        return Err(render_failed("the page image is malformed"));
    }
    let mask = match bitmap.width % 8 {
        0 => 0xFF,
        used => 0xFFu8 << (8 - used),
    };
    let mut rows = Vec::with_capacity(bitmap.bits.len());
    for row in bitmap.bits.chunks_exact(bitmap.stride) {
        let start = rows.len();
        rows.extend(row.iter().map(|byte| !byte));
        // Padding bits of the row's last byte stay 0.
        if let Some(last) = rows[start..].last_mut() {
            *last &= mask;
        }
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, bitmap.width, bitmap.height);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::One);
    let mut writer = encoder
        .write_header()
        .map_err(|err| render_failed(format!("cannot encode the preview: {err}")))?;
    writer
        .write_image_data(&rows)
        .map_err(|err| render_failed(format!("cannot encode the preview: {err}")))?;
    writer
        .finish()
        .map_err(|err| render_failed(format!("cannot encode the preview: {err}")))?;
    Ok(out)
}

/// PNG of `gray` scaled so its longest side is at most 320 px.
fn thumbnail_png(gray: &image::GrayImage) -> Result<Vec<u8>, AgentError> {
    let (width, height) = (gray.width(), gray.height());
    if width == 0 || height == 0 {
        return Err(render_failed("the page has no size"));
    }
    let longest = width.max(height);
    let scaled = if longest > THUMBNAIL_SIDE {
        let factor = f64::from(THUMBNAIL_SIDE) / f64::from(longest);
        let new_width = ((f64::from(width) * factor).round() as u32).max(1);
        let new_height = ((f64::from(height) * factor).round() as u32).max(1);
        image::imageops::resize(
            gray,
            new_width,
            new_height,
            image::imageops::FilterType::Triangle,
        )
    } else {
        gray.clone()
    };
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(
            scaled.as_raw(),
            scaled.width(),
            scaled.height(),
            image::ExtendedColorType::L8,
        )
        .map_err(|err| render_failed(format!("cannot encode the thumbnail: {err}")))?;
    Ok(out)
}

/// Gray copy of a raster.
fn gray_image(raster: &PageRaster) -> Result<image::GrayImage, AgentError> {
    let (width, height) = (raster.width, raster.height);
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| render_failed("the page is too large"))?;
    let data = match raster.channels {
        1 if raster.data.len() == pixels => raster.data.clone(),
        3 if raster.data.len() == pixels * 3 => raster
            .data
            .as_chunks::<3>()
            .0
            .iter()
            .map(|rgb| {
                ((299 * u32::from(rgb[0])
                    + 587 * u32::from(rgb[1])
                    + 114 * u32::from(rgb[2])
                    + 500)
                    / 1000) as u8
            })
            .collect(),
        _ => return Err(render_failed("the page image is malformed")),
    };
    image::GrayImage::from_raw(width, height, data)
        .ok_or_else(|| render_failed("the page image is malformed"))
}

/// Gray copy of a 1-bit page (a set bit is a black dot).
fn gray_image_of_bitmap(bitmap: &Bitmap) -> Result<image::GrayImage, AgentError> {
    if bitmap.stride == 0 || bitmap.bits.len() < bitmap.stride * bitmap.height as usize {
        return Err(render_failed("the page image is malformed"));
    }
    let mut data = Vec::with_capacity(bitmap.width as usize * bitmap.height as usize);
    for row in bitmap.bits.chunks_exact(bitmap.stride) {
        for x in 0..bitmap.width {
            let black = row[x as usize / 8] & (0x80 >> (x % 8)) != 0;
            data.push(if black { 0 } else { 255 });
        }
    }
    image::GrayImage::from_raw(bitmap.width, bitmap.height, data)
        .ok_or_else(|| render_failed("the page image is malformed"))
}

/// Thumbnail of a document's page 1, laid out on `target` like the print.
pub(crate) fn thumbnail_of_document(
    document: &Document,
    target: &TargetPage,
    settings: &DocumentSettings,
) -> Result<Vec<u8>, AgentError> {
    let longest_mm = match target.height_mm {
        Some(height_mm) => f64::from(target.width_mm.max(height_mm)),
        None => f64::from(target.width_mm),
    };
    let dpi = ((f64::from(THUMBNAIL_SIDE) * 25.4) / longest_mm)
        .ceil()
        .clamp(1.0, f64::from(u16::MAX)) as u16;
    let request = RasterRequest {
        dpi_x: dpi,
        dpi_y: dpi,
        page: *target,
        orientation: None,
        scale: settings.scale,
        pages: Some(std::iter::once(1..=1).collect()),
        color: false,
    };
    let mut raster = None;
    raster::render_pages(document, &request, &mut |page| {
        raster = Some(page);
        Ok(())
    })?;
    let raster = raster.ok_or_else(|| render_failed("the document has no first page"))?;
    thumbnail_png(&gray_image(&raster)?)
}

/// Thumbnail of a 1-bit page, as the command-language printer receives it.
pub(crate) fn thumbnail_of_bitmap(bitmap: &Bitmap) -> Result<Vec<u8>, AgentError> {
    thumbnail_png(&gray_image_of_bitmap(bitmap)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::{JobContent, Source};
    use crate::model::{Calibration, Media, PrintOptions, PrinterState, Scale};
    use crate::printers::{NewNetworkPrinter, Printer};
    use crate::testing::{FakeHtmlRenderer, FakeSystem, TestAgent};

    const PRINTER: &str = "Printer A";

    fn request(content: JobContent, options: Option<PrintOptions>) -> JobRequest {
        JobRequest {
            printer: None,
            content,
            copies: None,
            idempotency_key: None,
            document_name: None,
            options,
        }
    }

    fn pdf_content() -> JobContent {
        JobContent::Pdf {
            data: STANDARD.encode(crate::document::test_page_pdf()),
        }
    }

    fn png_of(page: &PreviewPage) -> Vec<u8> {
        STANDARD.decode(&page.png).unwrap()
    }

    fn label() -> crate::model::LabelTemplate {
        crate::model::LabelTemplate {
            width_mm: 60.0,
            height_mm: 40.0,
            gap_mm: 2.0,
            title: Some("x".to_owned()),
            barcode: None,
            lines: Vec::new(),
        }
    }

    fn raw_printer(t: &TestAgent, name: &str, profile: PrinterProfile) -> Printer {
        t.agent
            .add_network_printer(NewNetworkPrinter {
                name: name.to_owned(),
                host: "127.0.0.1".to_owned(),
                port: Some(9100),
                protocol: None,
                path: None,
                profile: Some(profile),
            })
            .unwrap()
    }

    #[tokio::test]
    async fn raw_text_and_label_have_no_preview() {
        let t = TestAgent::start(FakeSystem::new(&[(PRINTER, PrinterState::Ready)])).await;
        for content in [
            JobContent::Raw {
                data: "QQ==".to_owned(),
            },
            JobContent::Text {
                text: "hi".to_owned(),
                encoding: None,
            },
            JobContent::Label { label: label() },
        ] {
            let err = t
                .agent
                .preview(request(content, None), Source::Local, None)
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::PreviewUnavailable);
        }
        for max_pages in [0u8, 51] {
            let err = t
                .agent
                .preview(request(pdf_content(), None), Source::Local, Some(max_pages))
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::BadRequest);
        }
        // Validation is the same as for submitting, and nothing is queued.
        let err = t
            .agent
            .preview(
                request(
                    pdf_content(),
                    Some(PrintOptions {
                        paper: Some("a3".to_owned()),
                        ..Default::default()
                    }),
                ),
                Source::Local,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedOption);
        assert!(t.agent.jobs().is_empty());
    }

    #[tokio::test]
    async fn system_printers_preview_gray_or_color_pages_at_150_dpi() {
        let t = TestAgent::start(FakeSystem::new(&[(PRINTER, PrinterState::Ready)])).await;
        let gray = t
            .agent
            .preview(
                request(
                    pdf_content(),
                    Some(PrintOptions {
                        color: Some(ColorMode::Monochrome),
                        ..Default::default()
                    }),
                ),
                Source::Local,
                None,
            )
            .await
            .unwrap();
        assert!(!gray.exact);
        assert_eq!(gray.dpi, 150);
        assert_eq!(gray.total_pages, 1);
        assert_eq!(gray.pages.len(), 1);
        let page = &gray.pages[0];
        assert_eq!((page.width_px, page.height_px), (1240, 1754));
        assert!((page.width_mm - 210.0).abs() < 0.05);
        assert!((page.height_mm - 297.0).abs() < 0.05);
        let image = image::load_from_memory(&png_of(page)).unwrap();
        assert_eq!(image.color(), image::ColorType::L8);
        // The test page has dark text and a white background.
        assert!(image.to_luma8().pixels().any(|pixel| pixel[0] < 128));
        assert!(image.to_luma8().pixels().any(|pixel| pixel[0] > 200));

        // The printer is color: the pages are color unless monochrome is asked.
        let color = t
            .agent
            .preview(request(pdf_content(), None), Source::Local, None)
            .await
            .unwrap();
        let image = image::load_from_memory(&png_of(&color.pages[0])).unwrap();
        assert_eq!(image.color(), image::ColorType::Rgb8);
        assert!(t.agent.jobs().is_empty());
    }

    #[tokio::test]
    async fn max_pages_limits_the_pages_and_total_pages_counts_them() {
        use crate::pdf_post::testing::rect;
        let pages = crate::pdf_post::testing::pages_pdf(
            210.0,
            297.0,
            &[
                &rect(10.0, 10.0, 10.0, 10.0, 297.0),
                &rect(10.0, 10.0, 10.0, 10.0, 297.0),
                &rect(10.0, 10.0, 10.0, 10.0, 297.0),
            ],
        );
        let t = TestAgent::start(FakeSystem::new(&[(PRINTER, PrinterState::Ready)])).await;
        let content = JobContent::Pdf {
            data: STANDARD.encode(&pages),
        };
        let preview = t
            .agent
            .preview(request(content.clone(), None), Source::Local, Some(2))
            .await
            .unwrap();
        assert_eq!(preview.pages.len(), 2);
        assert_eq!(preview.total_pages, 3);

        // A page selection counts its pages, not the document's.
        let preview = t
            .agent
            .preview(
                request(
                    content,
                    Some(PrintOptions {
                        pages: Some("2-3".to_owned()),
                        ..Default::default()
                    }),
                ),
                Source::Local,
                None,
            )
            .await
            .unwrap();
        assert_eq!(preview.pages.len(), 2);
        assert_eq!(preview.total_pages, 2);
    }

    #[tokio::test]
    async fn huge_pages_lower_the_dpi_to_stay_within_4_megapixels() {
        let t = TestAgent::start(FakeSystem::new(&[(PRINTER, PrinterState::Ready)])).await;
        let preview = t
            .agent
            .preview(
                request(
                    pdf_content(),
                    Some(PrintOptions {
                        paper_size: Some(crate::model::PaperSize {
                            width_mm: 600.0,
                            height_mm: 600.0,
                        }),
                        ..Default::default()
                    }),
                ),
                Source::Local,
                None,
            )
            .await
            .unwrap();
        assert!(preview.dpi < PREVIEW_DPI, "{}", preview.dpi);
        let page = &preview.pages[0];
        assert!(u64::from(page.width_px) * u64::from(page.height_px) <= MAX_PREVIEW_PIXELS);
        // Still the requested paper, at the lower resolution.
        assert!((page.width_mm - 600.0).abs() < 1.0, "{}", page.width_mm);
        assert!((page.height_mm - 600.0).abs() < 1.0, "{}", page.height_mm);
    }

    #[tokio::test]
    async fn command_printers_preview_the_exact_one_bit_pages_without_calibration() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        let profile = |calibration: Calibration| PrinterProfile {
            language: crate::model::CommandLanguage::Tspl,
            dpi: 203,
            media: Some(Media {
                width_mm: 60.0,
                height_mm: Some(40.0),
                gap_mm: 2.0,
            }),
            calibration,
            ..PrinterProfile::default()
        };
        let plain = raw_printer(&t, "Labels", profile(Calibration::default()));
        let shifted = raw_printer(
            &t,
            "Shifted",
            profile(Calibration {
                offset_x_mm: 5.0,
                offset_y_mm: 5.0,
                scale_x_percent: 105.0,
                ..Calibration::default()
            }),
        );
        // A 60 x 40 mm page with a black square in its top-left corner,
        // the same size as the media.
        let content = JobContent::Pdf {
            data: STANDARD.encode(crate::pdf_post::testing::page_pdf(
                60.0,
                40.0,
                &crate::pdf_post::testing::rect(5.0, 5.0, 10.0, 10.0, 40.0),
            )),
        };
        let preview = |printer: &Printer| {
            let request = JobRequest {
                printer: Some(printer.id.clone()),
                ..request(content.clone(), None)
            };
            t.agent.preview(request, Source::Local, None)
        };
        let exact = preview(&plain).await.unwrap();
        assert!(exact.exact);
        assert_eq!(exact.dpi, 203);
        assert_eq!(exact.total_pages, 1);
        let page = &exact.pages[0];
        // 60 x 40 mm at 203 dpi.
        assert_eq!((page.width_px, page.height_px), (480, 320));
        assert!((page.width_mm - 60.0).abs() < 0.1);
        assert!((page.height_mm - 40.0).abs() < 0.1);
        let png = png_of(page);
        let mut decoder = png::Decoder::new(std::io::Cursor::new(&png));
        decoder.set_transformations(png::Transformations::IDENTITY);
        let mut reader = decoder.read_info().unwrap();
        let info = reader.info();
        assert_eq!(info.width, 480);
        assert_eq!(info.height, 320);
        assert_eq!(info.color_type, png::ColorType::Grayscale);
        assert_eq!(info.bit_depth, png::BitDepth::One);
        let mut buffer = vec![0u8; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut buffer).unwrap();
        assert_eq!(frame.buffer_size(), 480 / 8 * 320);
        assert!(
            buffer[..frame.buffer_size()]
                .iter()
                .any(|&byte| byte != 0xFF)
        );
        assert!(buffer[..frame.buffer_size()].iter().any(|&byte| byte != 0));

        // The calibration is not applied to previews.
        let calibrated = preview(&shifted).await.unwrap();
        assert_eq!(calibrated.pages[0].png, page.png);
        assert!(t.agent.jobs().is_empty());
    }

    #[tokio::test]
    async fn html_previews_are_rendered_and_never_queued() {
        let renderer = FakeHtmlRenderer::ok(crate::document::test_page_pdf());
        let t = TestAgent::start_with_html(
            FakeSystem::new(&[(PRINTER, PrinterState::Ready)]),
            renderer.clone(),
        )
        .await;
        let preview = t
            .agent
            .preview(
                request(
                    JobContent::Html {
                        html: "<p>hello</p>".to_owned(),
                    },
                    None,
                ),
                Source::Local,
                None,
            )
            .await
            .unwrap();
        assert_eq!(preview.total_pages, 1);
        let calls = renderer.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].html, "<p>hello</p>");
        assert_eq!(calls[0].page.width_mm, 210.0);
        assert_eq!(calls[0].page.height_mm, 297.0);
        assert!(t.agent.jobs().is_empty());

        // Without a renderer the HTML cannot be previewed.
        let t = TestAgent::start(FakeSystem::new(&[(PRINTER, PrinterState::Ready)])).await;
        let err = t
            .agent
            .preview(
                request(
                    JobContent::Html {
                        html: "<p>x</p>".to_owned(),
                    },
                    None,
                ),
                Source::Local,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::HtmlUnavailable);
    }

    #[tokio::test]
    async fn template_previews_bind_one_page_per_record() {
        let renderer = FakeHtmlRenderer::ok(crate::document::test_page_pdf());
        let t = TestAgent::start_with_html(
            FakeSystem::new(&[(PRINTER, PrinterState::Ready)]),
            renderer.clone(),
        )
        .await;
        let template: crate::template::PrintTemplate = serde_json::from_value(serde_json::json!({
            "version": 1,
            "page": { "widthMm": 60, "heightMm": 40 },
            "elements": [{
                "type": "text",
                "id": "name",
                "xMm": 2, "yMm": 2, "widthMm": 50, "heightMm": 10,
                "text": "Hello {{name}}"
            }]
        }))
        .unwrap();
        let preview = t
            .agent
            .preview(
                request(
                    JobContent::Template {
                        template: Box::new(template),
                        data: Some(serde_json::json!([{ "name": "Ann" }, { "name": "Bob" }])),
                    },
                    None,
                ),
                Source::Local,
                None,
            )
            .await
            .unwrap();
        let calls = renderer.calls();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].html.contains("Hello Ann"), "{}", calls[0].html);
        assert!(calls[0].html.contains("Hello Bob"), "{}", calls[0].html);
        // The template's own page size is the paper; templates render on
        // the page height plus a pad that is cropped off afterwards.
        assert_eq!(calls[0].page.width_mm, 60.0);
        assert_eq!(calls[0].page.height_mm, 41.0);
        // The fake renderer returns one A4 page regardless.
        assert_eq!(preview.total_pages, 1);
        assert!(t.agent.jobs().is_empty());
    }

    #[tokio::test]
    async fn continuous_roll_previews_are_trimmed_to_the_content() {
        use crate::pdf_post::testing::{page_pdf, rect};
        // An 80 mm roll laid out on the 1000 mm page, content in the top
        // 20 mm only.
        let roll_pdf = page_pdf(80.0, 1000.0, &rect(10.0, 10.0, 10.0, 10.0, 1000.0));
        let renderer = FakeHtmlRenderer::ok(roll_pdf);
        let t = TestAgent::start_with_html(FakeSystem::new(&[]), renderer.clone()).await;
        let printer = raw_printer(
            &t,
            "Roll",
            PrinterProfile {
                language: crate::model::CommandLanguage::Tspl,
                dpi: 203,
                media: Some(Media {
                    width_mm: 80.0,
                    height_mm: None,
                    gap_mm: 0.0,
                }),
                ..PrinterProfile::default()
            },
        );
        let preview = t
            .agent
            .preview(
                JobRequest {
                    printer: Some(printer.id.clone()),
                    ..request(
                        JobContent::Html {
                            html: "<p>receipt</p>".to_owned(),
                        },
                        None,
                    )
                },
                Source::Local,
                None,
            )
            .await
            .unwrap();
        assert!(preview.exact);
        assert_eq!(preview.dpi, 203);
        let page = &preview.pages[0];
        // 80 mm wide (203 dpi: 639 px); the 1000 mm page was trimmed to the
        // 20 mm of content plus the 2 mm trailer (16 px).
        assert_eq!(page.width_px, 639);
        assert!(
            (170..=185).contains(&page.height_px),
            "height {}",
            page.height_px
        );
        assert!(page.height_mm < 25.0, "{}", page.height_mm);
        let calls = renderer.calls();
        assert_eq!(calls[0].page.width_mm, 80.0);
        assert_eq!(calls[0].page.height_mm, document::CONTINUOUS_HTML_PAGE_MM);
        assert_eq!(calls[0].page.height_mm, 1000.0);
        assert!(t.agent.jobs().is_empty());
    }

    #[tokio::test]
    async fn thumbnails_have_a_320_px_longest_side() {
        // A4 document page on the default paper.
        let target = TargetPage {
            width_mm: 210.0,
            height_mm: Some(297.0),
        };
        let settings = DocumentSettings {
            paper: crate::system::PaperChoice::DriverDefault,
            orientation: None,
            duplex: None,
            color: None,
            scale: Scale::Actual,
            pages: None,
            tray: None,
            copies: 1,
        };
        let document = Document::Pdf(crate::document::test_page_pdf());
        let png = thumbnail_of_document(&document, &target, &settings).unwrap();
        let image = image::load_from_memory(&png).unwrap();
        assert_eq!(image.width().max(image.height()), THUMBNAIL_SIDE);
        assert!(image.width() < image.height());
        assert!(image.to_luma8().pixels().any(|pixel| pixel[0] < 128));
    }
}

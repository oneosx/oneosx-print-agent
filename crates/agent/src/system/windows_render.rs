//! Document rendering and GDI output for system printers.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io::Cursor;
use std::mem::size_of;
use std::ops::RangeInclusive;

use ::windows::Data::Pdf::{PdfDocument, PdfPage, PdfPageRenderOptions};
use ::windows::Foundation::{Rect, Size};
use ::windows::Graphics::Imaging::BitmapEncoder;
use ::windows::Storage::Streams::{DataReader, DataWriter, InMemoryRandomAccessStream};
use ::windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDCW, DIB_RGB_COLORS, DeleteDC,
    GET_DEVICE_CAPS_INDEX, GetDeviceCaps, HALFTONE, HDC, HORZRES, LOGPIXELSX, LOGPIXELSY,
    PHYSICALHEIGHT, PHYSICALOFFSETX, PHYSICALOFFSETY, PHYSICALWIDTH, ResetDCW, SRCCOPY,
    SetStretchBltMode, StretchDIBits, VERTRES,
};
use ::windows::Win32::Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage};
use ::windows::core::{Error, PCWSTR};
use image::ImageDecoder as _;

use super::{DevModeSpec, DevmodeBuf, Printer, describe, merged_devmode, spooler_error, to_wide};
use crate::document::MAX_PAGES;
use crate::error::{AgentError, ErrorCode};
use crate::model::{Orientation, Scale};
use crate::system::{Document, DocumentOutcome, DocumentSettings};

/// DIPs per inch; `Windows.Data.Pdf` page sizes are expressed in DIPs.
const DIP_PER_INCH: f32 = 96.0;

/// Height in pixels of one raster band. Keeping each render under the PDF
/// renderer's per-image size limit also bounds peak memory use.
const BAND_HEIGHT: i32 = 256;

/// Maximum width or height of a rendered page, in pixels.
const MAX_RENDER_DIMENSION: i32 = 32_768;

/// Image limits matching the document validator's limits.
const MAX_IMAGE_DIMENSION: u32 = 20_000;
const MAX_IMAGE_PIXELS: u64 = 100_000_000;

/// A document loaded for printing, with its selected pages.
enum Source {
    Pdf {
        pdf: PdfSource,
        /// 1-based page numbers to print.
        pages: Vec<u32>,
    },
    Image {
        image: image::RgbaImage,
    },
}

/// A loaded PDF document and the in-memory stream that keeps it alive.
struct PdfSource {
    document: PdfDocument,
    _stream: InMemoryRandomAccessStream,
}

impl PdfSource {
    fn load(data: &[u8]) -> Result<Self, AgentError> {
        let stream = InMemoryRandomAccessStream::new().map_err(|err| {
            invalid_document(format!(
                "cannot create the PDF input stream: {}",
                describe(&err)
            ))
        })?;
        let output = stream.GetOutputStreamAt(0).map_err(|err| {
            invalid_document(format!(
                "cannot open the PDF input stream: {}",
                describe(&err)
            ))
        })?;
        let writer = DataWriter::CreateDataWriter(&output).map_err(|err| {
            invalid_document(format!("cannot write the PDF data: {}", describe(&err)))
        })?;
        writer.WriteBytes(data).map_err(|err| {
            invalid_document(format!("cannot write the PDF data: {}", describe(&err)))
        })?;
        writer
            .StoreAsync()
            .map_err(|err| {
                invalid_document(format!("cannot store the PDF data: {}", describe(&err)))
            })?
            .join()
            .map_err(|err| {
                invalid_document(format!("cannot store the PDF data: {}", describe(&err)))
            })?;
        writer
            .FlushAsync()
            .map_err(|err| {
                invalid_document(format!("cannot flush the PDF data: {}", describe(&err)))
            })?
            .join()
            .map_err(|err| {
                invalid_document(format!("cannot flush the PDF data: {}", describe(&err)))
            })?;
        writer.DetachStream().map_err(|err| {
            invalid_document(format!("cannot detach the PDF stream: {}", describe(&err)))
        })?;
        stream.Seek(0).map_err(|err| {
            invalid_document(format!("cannot rewind the PDF stream: {}", describe(&err)))
        })?;
        let document = PdfDocument::LoadFromStreamAsync(&stream)
            .map_err(|err| invalid_document(format!("cannot open the PDF: {}", describe(&err))))?
            .join()
            .map_err(|err| invalid_document(format!("cannot open the PDF: {}", describe(&err))))?;
        if document.IsPasswordProtected().map_err(|err| {
            invalid_document(format!("cannot inspect the PDF: {}", describe(&err)))
        })? {
            return Err(invalid_document(
                "password-protected PDFs are not supported",
            ));
        }
        Ok(Self {
            document,
            _stream: stream,
        })
    }
}

/// Device geometry of the printer DC in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Metrics {
    dpi_x: i32,
    dpi_y: i32,
    horz_res: i32,
    vert_res: i32,
    physical_width: i32,
    physical_height: i32,
    offset_x: i32,
    offset_y: i32,
}

/// Destination rectangle on the printer page, in device pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Placement {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// Destination rectangle of one raster band, in device pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BandDest {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// Geometry of one source band before placement.
#[derive(Debug, Clone, Copy)]
struct Band {
    natural_w: i32,
    natural_h: i32,
    top: i32,
    height: i32,
    rotate_cw: bool,
}

/// Renders and prints `document` as one spooler job.
pub(super) fn print(
    printer: &Printer,
    document_name: &str,
    document: &Document,
    settings: &DocumentSettings,
    spec: DevModeSpec,
    output_file: Option<&str>,
) -> Result<DocumentOutcome, AgentError> {
    let source = match document {
        Document::Pdf(data) => {
            let pdf = PdfSource::load(data)?;
            let page_count = pdf.document.PageCount().map_err(|err| {
                invalid_document(format!(
                    "cannot read the PDF page count: {}",
                    describe(&err)
                ))
            })?;
            let pages = select_pages(page_count, settings.pages.as_deref())?;
            Source::Pdf { pdf, pages }
        }
        Document::Image(data) => {
            let image = decode_image(data)?;
            // Validate an explicit page selection against the single image page.
            select_pages(1, settings.pages.as_deref())?;
            Source::Image { image }
        }
    };

    let first_orientation = match settings.orientation {
        Some(orientation) => orientation,
        None => first_page_orientation(&source)?,
    };
    let devmodes = match settings.orientation {
        Some(_) => Devmodes::Fixed(merged_devmode(printer, &spec)?),
        None => Devmodes::PerPage {
            portrait: merged_devmode(printer, &spec.with_orientation(Orientation::Portrait))?,
            landscape: merged_devmode(printer, &spec.with_orientation(Orientation::Landscape))?,
        },
    };

    let mut current_orientation = first_orientation;
    let mut dc = PrintDc::create(printer, devmodes.get(current_orientation))?;
    dc.start_document(document_name, output_file)?;

    let pages_sent = match &source {
        Source::Pdf { pdf, pages } => {
            for &page_number in pages {
                let index = page_number.saturating_sub(1);
                let page = pdf.document.GetPage(index).map_err(|err| {
                    render_failed(format!(
                        "cannot access PDF page {page_number}: {}",
                        describe(&err)
                    ))
                })?;
                let size = page.Size().map_err(|err| {
                    render_failed(format!(
                        "cannot read the size of PDF page {page_number}: {}",
                        describe(&err)
                    ))
                })?;
                let natural_orientation = natural_orientation(size.Width, size.Height);
                let orientation = settings.orientation.unwrap_or(natural_orientation);
                if orientation != current_orientation {
                    dc.reset(devmodes.get(orientation))?;
                    current_orientation = orientation;
                }
                let rotate_cw = orientation != natural_orientation;

                dc.start_page()?;
                let metrics = device_metrics(dc.hdc())?;
                let natural_w = dips_to_pixels(size.Width, metrics.dpi_x)?;
                let natural_h = dips_to_pixels(size.Height, metrics.dpi_y)?;
                let placement =
                    place_for(natural_w, natural_h, rotate_cw, settings.scale, &metrics);
                draw_pdf_page(
                    dc.hdc(),
                    &page,
                    size,
                    natural_w,
                    natural_h,
                    &placement,
                    rotate_cw,
                )?;
                if let Err(err) = page.Close() {
                    tracing::warn!(error = %err.message(), "closing the PDF page failed");
                }
                dc.end_page()?;
            }
            u32::try_from(pages.len()).unwrap_or(u32::MAX)
        }
        Source::Image { image } => {
            let natural_w = i32::try_from(image.width())
                .map_err(|_| render_failed("the image is too wide to print"))?;
            let natural_h = i32::try_from(image.height())
                .map_err(|_| render_failed("the image is too tall to print"))?;
            let natural_orientation =
                natural_orientation(image.width() as f32, image.height() as f32);
            let orientation = settings.orientation.unwrap_or(natural_orientation);
            let rotate_cw = orientation != natural_orientation;

            dc.start_page()?;
            let metrics = device_metrics(dc.hdc())?;
            let placement = place_for(natural_w, natural_h, rotate_cw, settings.scale, &metrics);
            draw_image_page(dc.hdc(), image, natural_w, natural_h, &placement, rotate_cw)?;
            dc.end_page()?;
            1
        }
    };

    let job_id = dc.finish()?;
    Ok(DocumentOutcome {
        job_id: Some(job_id),
        pages: Some(pages_sent),
    })
}

enum Devmodes {
    Fixed(DevmodeBuf),
    PerPage {
        portrait: DevmodeBuf,
        landscape: DevmodeBuf,
    },
}

impl Devmodes {
    fn get(&self, orientation: Orientation) -> &DevmodeBuf {
        match self {
            Self::Fixed(devmode) => devmode,
            Self::PerPage {
                portrait,
                landscape,
            } => match orientation {
                Orientation::Portrait => portrait,
                Orientation::Landscape => landscape,
            },
        }
    }
}

fn first_page_orientation(source: &Source) -> Result<Orientation, AgentError> {
    match source {
        Source::Pdf { pdf, pages } => {
            let page_number = pages
                .first()
                .copied()
                .ok_or_else(|| invalid_page_range("no pages are selected"))?;
            let page = pdf
                .document
                .GetPage(page_number.saturating_sub(1))
                .map_err(|err| {
                    render_failed(format!(
                        "cannot access PDF page {page_number}: {}",
                        describe(&err)
                    ))
                })?;
            let size = page.Size().map_err(|err| {
                render_failed(format!(
                    "cannot read the size of PDF page {page_number}: {}",
                    describe(&err)
                ))
            })?;
            let _ = page.Close();
            Ok(natural_orientation(size.Width, size.Height))
        }
        Source::Image { image } => Ok(natural_orientation(
            image.width() as f32,
            image.height() as f32,
        )),
    }
}

/// Validates and expands the selected 1-based page ranges.
fn select_pages(
    page_count: u32,
    ranges: Option<&[RangeInclusive<u32>]>,
) -> Result<Vec<u32>, AgentError> {
    if page_count == 0 {
        return Err(invalid_document("the document has no pages"));
    }
    if page_count > MAX_PAGES {
        return Err(too_many_pages(format!(
            "the document has {page_count} pages; at most {MAX_PAGES} are supported"
        )));
    }
    let Some(ranges) = ranges else {
        return Ok((1..=page_count).collect());
    };
    if ranges.is_empty() {
        return Err(invalid_page_range("no pages are selected"));
    }
    let mut pages = Vec::new();
    let mut previous_end = 0u32;
    let mut total = 0u64;
    for range in ranges {
        let start = *range.start();
        let end = *range.end();
        if start == 0 {
            return Err(invalid_page_range("pages are 1-based"));
        }
        if start > end {
            return Err(invalid_page_range(format!(
                "page range {start}-{end} is reversed"
            )));
        }
        if end > page_count {
            return Err(invalid_page_range(format!(
                "page {end} is beyond the document's {page_count} pages"
            )));
        }
        if start <= previous_end {
            return Err(invalid_page_range(
                "page ranges must be sorted and non-overlapping",
            ));
        }
        total += u64::from(end - start + 1);
        if total > u64::from(MAX_PAGES) {
            return Err(too_many_pages(format!(
                "at most {MAX_PAGES} pages can be selected"
            )));
        }
        pages.extend(start..=end);
        previous_end = end;
    }
    Ok(pages)
}

fn dips_to_pixels(dips: f32, dpi: i32) -> Result<i32, AgentError> {
    if !dips.is_finite() || dips <= 0.0 || dpi <= 0 {
        return Err(render_failed("the page size is not usable"));
    }
    let pixels = f64::from(dips) * f64::from(dpi) / f64::from(DIP_PER_INCH);
    let pixels = pixels.round();
    if pixels < 1.0 || pixels > f64::from(MAX_RENDER_DIMENSION) {
        return Err(render_failed(format!(
            "the page is too large to render: {} x {} pixels",
            pixels, pixels
        )));
    }
    Ok(pixels as i32)
}

fn natural_orientation(width: f32, height: f32) -> Orientation {
    if width > height {
        Orientation::Landscape
    } else {
        Orientation::Portrait
    }
}

fn place_for(
    natural_w: i32,
    natural_h: i32,
    rotate_cw: bool,
    scale: Scale,
    metrics: &Metrics,
) -> Placement {
    if rotate_cw {
        place(natural_h, natural_w, scale, metrics)
    } else {
        place(natural_w, natural_h, scale, metrics)
    }
}

/// Computes the destination rectangle for content that is `natural_w` by
/// `natural_h` pixels after any rotation.
fn place(natural_w: i32, natural_h: i32, scale: Scale, metrics: &Metrics) -> Placement {
    match scale {
        Scale::Actual => Placement {
            x: -metrics.offset_x,
            y: -metrics.offset_y,
            width: natural_w,
            height: natural_h,
        },
        Scale::Fit => {
            let factor = (f64::from(metrics.horz_res) / f64::from(natural_w))
                .min(f64::from(metrics.vert_res) / f64::from(natural_h));
            let width = scaled_dimension(natural_w, factor);
            let height = scaled_dimension(natural_h, factor);
            Placement {
                x: (metrics.horz_res - width) / 2,
                y: (metrics.vert_res - height) / 2,
                width,
                height,
            }
        }
        Scale::Fill => {
            let factor = (f64::from(metrics.physical_width) / f64::from(natural_w))
                .max(f64::from(metrics.physical_height) / f64::from(natural_h));
            let width = scaled_dimension(natural_w, factor);
            let height = scaled_dimension(natural_h, factor);
            Placement {
                x: -metrics.offset_x + (metrics.physical_width - width) / 2,
                y: -metrics.offset_y + (metrics.physical_height - height) / 2,
                width,
                height,
            }
        }
    }
}

fn scaled_dimension(natural: i32, factor: f64) -> i32 {
    let value = (f64::from(natural) * factor).round();
    if value < 1.0 {
        1
    } else if value > f64::from(i32::MAX) {
        i32::MAX
    } else {
        value as i32
    }
}

/// Computes the destination rectangle of one source band.
fn band_destination(
    placement: &Placement,
    natural_h: i32,
    band_top: i32,
    band_height: i32,
    rotate_cw: bool,
) -> BandDest {
    if !rotate_cw {
        let scale = f64::from(placement.height) / f64::from(natural_h);
        let y0 = placement.y + (f64::from(band_top) * scale).round() as i32;
        let y1 = placement.y + (f64::from(band_top + band_height) * scale).round() as i32;
        BandDest {
            x: placement.x,
            y: y0,
            width: placement.width,
            height: (y1 - y0).max(1),
        }
    } else {
        // Rotated clockwise, the natural band `band_top..band_top+band_height`
        // becomes a vertical strip at the right side of the rotated page.
        let x_start = natural_h - band_top - band_height;
        let scale = f64::from(placement.width) / f64::from(natural_h);
        let x0 = placement.x + (f64::from(x_start) * scale).round() as i32;
        let x1 = placement.x + (f64::from(x_start + band_height) * scale).round() as i32;
        BandDest {
            x: x0,
            y: placement.y,
            width: (x1 - x0).max(1),
            height: placement.height,
        }
    }
}

fn device_metrics(hdc: HDC) -> Result<Metrics, AgentError> {
    let dpi_x = device_capability(hdc, LOGPIXELSX);
    let dpi_y = device_capability(hdc, LOGPIXELSY);
    let horz_res = device_capability(hdc, HORZRES);
    let vert_res = device_capability(hdc, VERTRES);
    if dpi_x <= 0 || dpi_y <= 0 || horz_res <= 0 || vert_res <= 0 {
        return Err(render_failed(
            "the printer reported an unusable printable area",
        ));
    }
    let physical_width = device_capability(hdc, PHYSICALWIDTH);
    let physical_height = device_capability(hdc, PHYSICALHEIGHT);
    let physical_width = if physical_width > 0 {
        physical_width
    } else {
        horz_res
    };
    let physical_height = if physical_height > 0 {
        physical_height
    } else {
        vert_res
    };
    Ok(Metrics {
        dpi_x,
        dpi_y,
        horz_res,
        vert_res,
        physical_width,
        physical_height,
        offset_x: device_capability(hdc, PHYSICALOFFSETX).max(0),
        offset_y: device_capability(hdc, PHYSICALOFFSETY).max(0),
    })
}

fn device_capability(hdc: HDC, index: GET_DEVICE_CAPS_INDEX) -> i32 {
    // SAFETY: `hdc` is a valid device context and `index` is one of the fixed
    // capability identifiers used below.
    unsafe { GetDeviceCaps(Some(hdc), index) }
}

fn draw_pdf_page(
    hdc: HDC,
    page: &PdfPage,
    page_size: Size,
    natural_w: i32,
    natural_h: i32,
    placement: &Placement,
    rotate_cw: bool,
) -> Result<(), AgentError> {
    let png_encoder = BitmapEncoder::PngEncoderId().map_err(|err| {
        render_failed(format!("cannot get the PNG encoder id: {}", describe(&err)))
    })?;
    let mut band_top = 0;
    while band_top < natural_h {
        let band_height = (natural_h - band_top).min(BAND_HEIGHT);
        // Partition the page in DIPs so bands meet exactly with no gap.
        let source_y = f64::from(page_size.Height) * f64::from(band_top) / f64::from(natural_h);
        let source_bottom =
            f64::from(page_size.Height) * f64::from(band_top + band_height) / f64::from(natural_h);
        let source_height = source_bottom - source_y;
        if source_height <= 0.0 {
            return Err(render_failed("the PDF page has an invalid height"));
        }

        let stream = InMemoryRandomAccessStream::new().map_err(|err| {
            render_failed(format!(
                "cannot create the PDF output stream: {}",
                describe(&err)
            ))
        })?;
        let options = PdfPageRenderOptions::new().map_err(|err| {
            render_failed(format!(
                "cannot create the PDF render options: {}",
                describe(&err)
            ))
        })?;
        options
            .SetSourceRect(Rect {
                X: 0.0,
                Y: source_y as f32,
                Width: page_size.Width,
                Height: source_height as f32,
            })
            .map_err(|err| render_failed(format!("cannot set the PDF band: {}", describe(&err))))?;
        options
            .SetDestinationWidth(natural_w as u32)
            .map_err(|err| {
                render_failed(format!("cannot set the PDF band width: {}", describe(&err)))
            })?;
        options
            .SetDestinationHeight(band_height as u32)
            .map_err(|err| {
                render_failed(format!(
                    "cannot set the PDF band height: {}",
                    describe(&err)
                ))
            })?;
        options.SetBitmapEncoderId(png_encoder).map_err(|err| {
            render_failed(format!(
                "cannot set the PDF band encoder: {}",
                describe(&err)
            ))
        })?;
        options.SetIsIgnoringHighContrast(true).map_err(|err| {
            render_failed(format!(
                "cannot set the PDF band options: {}",
                describe(&err)
            ))
        })?;
        page.RenderWithOptionsToStreamAsync(&stream, &options)
            .map_err(|err| {
                render_failed(format!("cannot render the PDF page: {}", describe(&err)))
            })?
            .join()
            .map_err(|err| {
                render_failed(format!("cannot render the PDF page: {}", describe(&err)))
            })?;
        let png = read_stream(&stream)?;
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .map_err(|err| render_failed(format!("cannot decode the rendered PDF band: {err}")))?;
        let rgba = decoded.into_rgba8();
        if rgba.width() != natural_w as u32 || rgba.height() != band_height as u32 {
            return Err(render_failed(format!(
                "the PDF renderer returned {}x{} for a {}x{} band",
                rgba.width(),
                rgba.height(),
                natural_w,
                band_height
            )));
        }
        draw_rgba_band(
            hdc,
            rgba.as_raw(),
            Band {
                natural_w,
                natural_h,
                top: band_top,
                height: band_height,
                rotate_cw,
            },
            placement,
        )?;
        band_top += band_height;
    }
    Ok(())
}

fn read_stream(stream: &InMemoryRandomAccessStream) -> Result<Vec<u8>, AgentError> {
    let size = stream.Size().map_err(|err| {
        render_failed(format!(
            "cannot read the rendered stream size: {}",
            describe(&err)
        ))
    })?;
    let length =
        u32::try_from(size).map_err(|_| render_failed("the rendered page band is too large"))?;
    if length == 0 {
        return Err(render_failed("the PDF renderer produced an empty stream"));
    }
    let input = stream.GetInputStreamAt(0).map_err(|err| {
        render_failed(format!(
            "cannot read the rendered page band: {}",
            describe(&err)
        ))
    })?;
    let reader = DataReader::CreateDataReader(&input).map_err(|err| {
        render_failed(format!(
            "cannot read the rendered page band: {}",
            describe(&err)
        ))
    })?;
    let loaded = reader
        .LoadAsync(length)
        .map_err(|err| render_failed(format!("cannot load the rendered band: {}", describe(&err))))?
        .join()
        .map_err(|err| {
            render_failed(format!("cannot load the rendered band: {}", describe(&err)))
        })?;
    if loaded == 0 {
        return Err(render_failed("the PDF renderer produced an empty stream"));
    }
    let loaded_len = usize::try_from(loaded)
        .map_err(|_| render_failed("the rendered page band is too large"))?;
    let mut bytes = vec![0u8; loaded_len];
    reader.ReadBytes(&mut bytes).map_err(|err| {
        render_failed(format!(
            "cannot copy the rendered page band: {}",
            describe(&err)
        ))
    })?;
    if let Err(err) = reader.Close() {
        tracing::warn!(error = %err.message(), "closing the WinRT data reader failed");
    }
    Ok(bytes)
}

fn draw_image_page(
    hdc: HDC,
    image: &image::RgbaImage,
    natural_w: i32,
    natural_h: i32,
    placement: &Placement,
    rotate_cw: bool,
) -> Result<(), AgentError> {
    let width = usize::try_from(image.width())
        .map_err(|_| render_failed("the image is too wide to print"))?;
    let raw = image.as_raw();
    let mut band_top = 0;
    while band_top < natural_h {
        let band_height = (natural_h - band_top).min(BAND_HEIGHT);
        let start = usize::try_from(band_top)
            .unwrap_or(0)
            .saturating_mul(width)
            .saturating_mul(4);
        let end = start.saturating_add(
            usize::try_from(band_height)
                .unwrap_or(0)
                .saturating_mul(width)
                .saturating_mul(4),
        );
        let band = raw.get(start..end).ok_or_else(|| {
            render_failed("the decoded image is shorter than its stated dimensions")
        })?;
        draw_rgba_band(
            hdc,
            band,
            Band {
                natural_w,
                natural_h,
                top: band_top,
                height: band_height,
                rotate_cw,
            },
            placement,
        )?;
        band_top += band_height;
    }
    Ok(())
}

fn draw_rgba_band(
    hdc: HDC,
    rgba_band: &[u8],
    band: Band,
    placement: &Placement,
) -> Result<(), AgentError> {
    let width = usize::try_from(band.natural_w)
        .map_err(|_| render_failed("the image band has an invalid width"))?;
    let height = usize::try_from(band.height)
        .map_err(|_| render_failed("the image band has an invalid height"))?;
    let expected = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| render_failed("the image band is too large"))?;
    if rgba_band.len() != expected {
        return Err(render_failed(
            "the image band buffer does not match its dimensions",
        ));
    }
    let bgra = to_bgra_on_white(rgba_band, width, height, band.rotate_cw);
    let (source_w, source_h) = if band.rotate_cw {
        (band.height, band.natural_w)
    } else {
        (band.natural_w, band.height)
    };
    let dest = band_destination(
        placement,
        band.natural_h,
        band.top,
        band.height,
        band.rotate_cw,
    );
    draw_dib(hdc, &bgra, source_w, source_h, dest)
}

/// Converts RGBA pixels to opaque BGRA over a white background, optionally
/// rotating the band 90 degrees clockwise for an orientation override.
fn to_bgra_on_white(rgba: &[u8], width: usize, height: usize, rotate_cw: bool) -> Vec<u8> {
    let mut out = vec![0u8; width * height * 4];
    if !rotate_cw {
        for (src, dst) in rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(out.as_chunks_mut::<4>().0.iter_mut())
        {
            let alpha = u32::from(src[3]);
            let inverse = 255 - alpha;
            dst[0] = composite_channel(src[2], alpha, inverse);
            dst[1] = composite_channel(src[1], alpha, inverse);
            dst[2] = composite_channel(src[0], alpha, inverse);
        }
        return out;
    }
    let out_w = height;
    let out_h = width;
    for out_y in 0..out_h {
        let src_x = out_y;
        for out_x in 0..out_w {
            let src_y = height - 1 - out_x;
            let src_idx = (src_y * width + src_x) * 4;
            let dst_idx = (out_y * out_w + out_x) * 4;
            let alpha = u32::from(rgba[src_idx + 3]);
            let inverse = 255 - alpha;
            out[dst_idx] = composite_channel(rgba[src_idx + 2], alpha, inverse);
            out[dst_idx + 1] = composite_channel(rgba[src_idx + 1], alpha, inverse);
            out[dst_idx + 2] = composite_channel(rgba[src_idx], alpha, inverse);
        }
    }
    out
}

fn composite_channel(value: u8, alpha: u32, inverse: u32) -> u8 {
    ((u32::from(value) * alpha + 255 * inverse + 127) / 255) as u8
}

fn draw_dib(
    hdc: HDC,
    bgra: &[u8],
    width: i32,
    height: i32,
    dest: BandDest,
) -> Result<(), AgentError> {
    if width <= 0 || height <= 0 || dest.width <= 0 || dest.height <= 0 {
        return Err(render_failed("the image band has an invalid size"));
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        ..BITMAPINFO::default()
    };
    // SAFETY: `hdc` is a valid printer DC, `bgra` holds `width * height * 4`
    // bytes (checked by the caller), and `info` is a valid top-down 32-bit
    // BITMAPINFO that outlives the call.
    let copied = unsafe {
        let _ = SetStretchBltMode(hdc, HALFTONE);
        StretchDIBits(
            hdc,
            dest.x,
            dest.y,
            dest.width,
            dest.height,
            0,
            0,
            width,
            height,
            Some(bgra.as_ptr().cast::<c_void>()),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        )
    };
    if copied <= 0 {
        return Err(render_failed(format!(
            "drawing to the printer failed: {}",
            describe(&Error::from_thread())
        )));
    }
    Ok(())
}

fn decode_image(data: &[u8]) -> Result<image::RgbaImage, AgentError> {
    let mut reader = image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|err| invalid_document(format!("cannot read the image: {err}")))?;
    match reader.format() {
        Some(image::ImageFormat::Png | image::ImageFormat::Jpeg) => {}
        Some(format) => {
            return Err(invalid_document(format!(
                "unsupported image format {format:?}; only PNG and JPEG are accepted"
            )));
        }
        None => {
            return Err(invalid_document(
                "unrecognized image format; only PNG and JPEG are accepted",
            ));
        }
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|err| invalid_document(format!("cannot decode the image: {err}")))?;
    let orientation = decoder
        .orientation()
        .map_err(|err| invalid_document(format!("cannot read the image orientation: {err}")))?;
    let mut image = image::DynamicImage::from_decoder(decoder)
        .map_err(|err| invalid_document(format!("cannot decode the image: {err}")))?;
    image.apply_orientation(orientation);
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0
        || height == 0
        || width > MAX_IMAGE_DIMENSION
        || height > MAX_IMAGE_DIMENSION
        || u64::from(width).saturating_mul(u64::from(height)) > MAX_IMAGE_PIXELS
    {
        return Err(invalid_document(format!(
            "image size {width}x{height} exceeds the limits"
        )));
    }
    Ok(rgba)
}

/// A printer device context with an optional started document. An unfinished
/// document is aborted on drop so a failed job is never printed later.
struct PrintDc {
    hdc: HDC,
    job_id: Option<u32>,
    finished: bool,
}

impl PrintDc {
    fn create(printer: &Printer, devmode: &DevmodeBuf) -> Result<Self, AgentError> {
        let driver = to_wide("WINSPOOL");
        // SAFETY: `driver` and the printer name are NUL-terminated UTF-16
        // strings, the port is null, and `devmode` is a valid driver DEVMODE
        // that outlives the call.
        let hdc = unsafe {
            CreateDCW(
                PCWSTR(driver.as_ptr()),
                PCWSTR(printer.wide_name.as_ptr()),
                PCWSTR::null(),
                Some(devmode.as_ptr()),
            )
        };
        if hdc.is_invalid() {
            return Err(spooler_error("CreateDCW", &Error::from_thread()));
        }
        Ok(Self {
            hdc,
            job_id: None,
            finished: false,
        })
    }

    fn hdc(&self) -> HDC {
        self.hdc
    }

    fn start_document(
        &mut self,
        document_name: &str,
        output_file: Option<&str>,
    ) -> Result<u32, AgentError> {
        let name = to_wide(&document_name.replace('\0', ""));
        let output = output_file.map(|path| to_wide(&path.replace('\0', "")));
        let info = DOCINFOW {
            cbSize: size_of::<DOCINFOW>() as i32,
            lpszDocName: PCWSTR(name.as_ptr()),
            lpszOutput: output
                .as_ref()
                .map_or(PCWSTR::null(), |path| PCWSTR(path.as_ptr())),
            lpszDatatype: PCWSTR::null(),
            fwType: 0,
        };
        // SAFETY: `self.hdc` is a valid printer DC, and `info` and the strings
        // it points to outlive the call.
        let job_id = unsafe { StartDocW(self.hdc, &info) };
        if job_id <= 0 {
            return Err(spooler_error("StartDocW", &Error::from_thread()));
        }
        let job_id = u32::try_from(job_id).map_err(|_| {
            AgentError::new(
                ErrorCode::SpoolerError,
                "StartDocW returned an invalid job id",
            )
        })?;
        self.job_id = Some(job_id);
        Ok(job_id)
    }

    fn reset(&mut self, devmode: &DevmodeBuf) -> Result<(), AgentError> {
        // SAFETY: `self.hdc` is a valid printer DC between pages, and
        // `devmode` is a valid driver DEVMODE that outlives the call.
        let result = unsafe { ResetDCW(self.hdc, devmode.as_ptr()) };
        if result.is_invalid() {
            return Err(spooler_error("ResetDCW", &Error::from_thread()));
        }
        if result != self.hdc {
            self.hdc = result;
        }
        Ok(())
    }

    fn start_page(&self) -> Result<(), AgentError> {
        // SAFETY: `self.hdc` is a valid printer DC with a started document.
        let result = unsafe { StartPage(self.hdc) };
        if result <= 0 {
            return Err(spooler_error("StartPage", &Error::from_thread()));
        }
        Ok(())
    }

    fn end_page(&self) -> Result<(), AgentError> {
        // SAFETY: `self.hdc` is a valid printer DC with a started page.
        let result = unsafe { EndPage(self.hdc) };
        if result <= 0 {
            return Err(spooler_error("EndPage", &Error::from_thread()));
        }
        Ok(())
    }

    fn finish(mut self) -> Result<u32, AgentError> {
        // SAFETY: `self.hdc` is a valid printer DC with a started document.
        let result = unsafe { EndDoc(self.hdc) };
        if result <= 0 {
            return Err(spooler_error("EndDoc", &Error::from_thread()));
        }
        self.finished = true;
        self.job_id.ok_or_else(|| {
            AgentError::new(
                ErrorCode::SpoolerError,
                "the spooler did not return a job id",
            )
        })
    }
}

impl Drop for PrintDc {
    fn drop(&mut self) {
        if self.job_id.is_some() && !self.finished {
            // SAFETY: a document was started on this DC and was not ended;
            // AbortDoc deletes the partially spooled job.
            let result = unsafe { AbortDoc(self.hdc) };
            if result <= 0 {
                tracing::warn!("AbortDoc failed");
            }
        }
        // SAFETY: `self.hdc` came from a successful CreateDCW and is deleted
        // exactly once here.
        if let Err(err) = unsafe { DeleteDC(self.hdc) }.ok() {
            tracing::warn!(error = %err.message(), "DeleteDC failed");
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> Metrics {
        Metrics {
            dpi_x: 300,
            dpi_y: 300,
            horz_res: 2400,
            vert_res: 3300,
            physical_width: 2480,
            physical_height: 3508,
            offset_x: 20,
            offset_y: 30,
        }
    }

    #[test]
    fn page_selection_expands_sorted_ranges() {
        let pages = select_pages(5, Some(&[1..=2, 4..=4])).unwrap();
        assert_eq!(pages, vec![1, 2, 4]);
        assert_eq!(select_pages(3, None).unwrap(), vec![1, 2, 3]);
    }

    #[test]
    fn page_selection_rejects_bad_ranges() {
        let cases: Vec<Vec<RangeInclusive<u32>>> = vec![
            vec![RangeInclusive::new(0, 1)],
            vec![RangeInclusive::new(3, 2)],
            vec![RangeInclusive::new(1, 6)],
            vec![RangeInclusive::new(3, 4), RangeInclusive::new(1, 2)],
            vec![RangeInclusive::new(1, 3), RangeInclusive::new(3, 4)],
            Vec::new(),
        ];
        for ranges in &cases {
            let err = select_pages(5, Some(ranges)).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidPageRange, "{ranges:?}");
        }
    }

    #[test]
    fn page_selection_enforces_the_page_limit() {
        let err = select_pages(MAX_PAGES + 1, None).unwrap_err();
        assert_eq!(err.code, ErrorCode::TooManyPages);
        let over_limit = [RangeInclusive::new(1, MAX_PAGES + 1)];
        let err = select_pages(1, Some(&over_limit)).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidPageRange);
        assert_eq!(
            select_pages(0, None).unwrap_err().code,
            ErrorCode::InvalidDocument
        );
    }

    #[test]
    fn actual_places_content_at_the_paper_origin() {
        let placement = place(600, 800, Scale::Actual, &metrics());
        assert_eq!(
            placement,
            Placement {
                x: -20,
                y: -30,
                width: 600,
                height: 800,
            }
        );
    }

    #[test]
    fn fit_centers_within_the_printable_area() {
        let placement = place(1200, 3300, Scale::Fit, &metrics());
        // min(2400/1200, 3300/3300) = 1.
        assert_eq!(
            placement,
            Placement {
                x: 600,
                y: 0,
                width: 1200,
                height: 3300,
            }
        );
        let placement = place(4800, 4000, Scale::Fit, &metrics());
        assert_eq!(
            placement,
            Placement {
                x: 0,
                y: 650,
                width: 2400,
                height: 2000,
            }
        );
    }

    #[test]
    fn fill_covers_the_physical_paper() {
        // 4:3 content on a 2480x3508 page: scale by height, crop the sides.
        let placement = place(1200, 900, Scale::Fill, &metrics());
        let expected_height = 3508;
        let expected_width = (1200.0_f64 * 3508.0 / 900.0).round() as i32;
        assert_eq!(placement.height, expected_height);
        assert_eq!(placement.width, expected_width);
        assert_eq!(placement.x, -20 + (2480 - expected_width) / 2);
        assert_eq!(placement.y, -30);
    }

    #[test]
    fn orientation_handles_portrait_landscape_and_square() {
        assert_eq!(natural_orientation(595.0, 842.0), Orientation::Portrait);
        assert_eq!(natural_orientation(842.0, 595.0), Orientation::Landscape);
        assert_eq!(natural_orientation(500.0, 500.0), Orientation::Portrait);
    }

    #[test]
    fn rgba_to_bgra_composites_alpha_onto_white() {
        let rgba = [255, 0, 0, 0, 0, 0, 255, 255];
        let bgra = to_bgra_on_white(&rgba, 2, 1, false);
        assert_eq!(&bgra[0..3], &[255, 255, 255]);
        assert_eq!(&bgra[4..7], &[255, 0, 0]);
    }

    #[test]
    fn rgba_to_bgra_rotates_a_band_clockwise() {
        // 2x1 source: red, blue. Rotated clockwise it is 1x2: red then blue.
        let rgba = [255, 0, 0, 255, 0, 0, 255, 255];
        let bgra = to_bgra_on_white(&rgba, 2, 1, true);
        assert_eq!(bgra.len(), 8);
        assert_eq!(&bgra[0..3], &[0, 0, 255]);
        assert_eq!(&bgra[4..7], &[255, 0, 0]);
    }

    #[test]
    fn rotated_band_destinations_partition_the_destination() {
        let placement = Placement {
            x: 10,
            y: 20,
            width: 1000,
            height: 500,
        };
        let first = band_destination(&placement, 1000, 0, 256, true);
        let second = band_destination(&placement, 1000, 256, 256, true);
        assert_eq!(first.y, placement.y);
        assert_eq!(first.height, placement.height);
        assert_eq!(first.width, second.width);
        assert_eq!(first.x, second.x + first.width);
    }
}

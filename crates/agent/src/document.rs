//! Document content validation and print option resolution.

use std::io::Cursor;
use std::ops::RangeInclusive;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::error::{AgentError, ErrorCode};
use crate::job::JobContent;
use crate::model::{
    Capabilities, ColorMode, Duplex, Halftone, Margins, Orientation, Paper, PrintOptions,
};
use crate::pdf_post;
use crate::raster::TargetPage;
use crate::render::{HtmlPage, HtmlRenderer};
use crate::system::{Document, DocumentSettings, PaperChoice};

/// Maximum number of pages selected or sent per copy.
pub(crate) const MAX_PAGES: u32 = 1000;
/// Maximum width and height of an image, in pixels.
const MAX_IMAGE_DIMENSION: u32 = 20_000;
/// Maximum pixel count of an image.
const MAX_IMAGE_PIXELS: u64 = 100_000_000;
/// Driver papers within this distance of a requested size are considered equal.
const PAPER_TOLERANCE_MM: f32 = 1.0;
const DEFAULT_PAGE_MM: (f32, f32) = (210.0, 297.0);
/// Page length HTML and templates are laid out on for continuous rolls;
/// trailing blank space is trimmed after rendering.
pub(crate) const CONTINUOUS_HTML_PAGE_MM: f32 = 1000.0;
/// Largest `options.header` and `options.footer`, in bytes.
pub(crate) const MAX_CHROME_BYTES: usize = 64 * 1024;
/// Smallest body area left by the margins, in millimetres.
const MIN_BODY_MM: f32 = 10.0;
/// Default top and bottom margin with a header or a footer, in millimetres.
const DEFAULT_CHROME_MARGIN_MM: f32 = 15.0;
/// Extra page height, as a fraction of the page, that template HTML is
/// rendered on: WebKit engines lay out a page box slightly smaller than the
/// requested height, so a `.page` div of exactly that height would spill
/// onto a blank page after every record.
const TEMPLATE_PAD_FRACTION: f32 = 0.005;

/// Extra height in millimetres templates are rendered on below the page:
/// 0.5 % of the page height, rounded up to a whole millimetre.
pub(crate) fn template_pad_mm(height_mm: f32) -> f32 {
    (height_mm * TEMPLATE_PAD_FRACTION).ceil()
}

/// Header and footer bands drawn in the page margins of HTML jobs, and the
/// margins the body is laid out inside.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HtmlChrome {
    pub header: Option<String>,
    pub footer: Option<String>,
    pub margins: Margins,
}

impl HtmlChrome {
    /// The page the body HTML is laid out on: the page minus the margins.
    pub(crate) fn body_page(&self, page: HtmlPage) -> HtmlPage {
        HtmlPage {
            width_mm: page.width_mm - self.margins.left - self.margins.right,
            height_mm: page.height_mm - self.margins.top - self.margins.bottom,
        }
    }
}

/// A document job ready to enter the queue.
#[derive(Debug, Clone)]
pub(crate) enum PreparedDocument {
    Document {
        document: Document,
        settings: DocumentSettings,
        /// Used where the agent converts pages to 1-bit itself (RAW
        /// printers); drivers and IPP printers handle grays on their own.
        halftone: Halftone,
    },
    Html {
        html: String,
        /// The full page; with `chrome` the body is laid out on
        /// [`HtmlChrome::body_page`] of it.
        page: HtmlPage,
        settings: DocumentSettings,
        halftone: Halftone,
        /// Header, footer and margins; `None` when the job sets none.
        chrome: Option<HtmlChrome>,
        /// Laid out on a continuous roll: trailing blank space is trimmed
        /// (and PDF output cropped to its content).
        continuous: bool,
        /// Height the page is rendered taller by before being cropped back
        /// to `page` (templates; see [`template_pad_mm`]).
        pad_mm: f32,
    },
}

/// Validates document content and resolves `options` against `capabilities`.
/// `raster_dpi` is the resolution the agent rasterizes pages at for this
/// printer (RAW command-language printers), when it does.
pub(crate) fn prepare(
    content: JobContent,
    options: Option<PrintOptions>,
    capabilities: &Capabilities,
    copies: u16,
    raster_dpi: Option<u16>,
) -> Result<PreparedDocument, AgentError> {
    if let JobContent::Template { template, data } = content {
        return prepare_template(&template, data, options, capabilities, copies, raster_dpi);
    }
    let options = options.unwrap_or_default();
    let html_content = matches!(content, JobContent::Html { .. });
    if !html_content
        && (options.header.is_some() || options.footer.is_some() || options.margins_mm.is_some())
    {
        return Err(bad_request(
            "options.header, options.footer and options.marginsMm are only supported for html jobs",
        ));
    }
    let settings = resolve_settings(&options, capabilities, copies)?;
    let halftone = options.halftone.unwrap_or_default();
    match content {
        JobContent::Pdf { data } => {
            let bytes = decode(&data)?;
            if bytes.is_empty() {
                return Err(empty_content());
            }
            crate::job::check_size(bytes.len())?;
            validate_pdf(&bytes)?;
            Ok(PreparedDocument::Document {
                document: Document::Pdf(bytes),
                settings,
                halftone,
            })
        }
        JobContent::Image { data } => {
            let bytes = decode(&data)?;
            if bytes.is_empty() {
                return Err(empty_content());
            }
            crate::job::check_size(bytes.len())?;
            validate_image(&bytes)?;
            Ok(PreparedDocument::Document {
                document: Document::Image(bytes),
                settings,
                halftone,
            })
        }
        JobContent::Html { html } => {
            if html.trim().is_empty() {
                return Err(empty_content());
            }
            crate::job::check_size(html.len())?;
            let page = html_page(&settings, capabilities);
            let continuous = continuous_paper(&settings, capabilities);
            let chrome = html_chrome(&options, &page, continuous)?;
            Ok(PreparedDocument::Html {
                html,
                page,
                settings,
                halftone,
                chrome,
                continuous,
                pad_mm: 0.0,
            })
        }
        _ => Err(AgentError::new(
            ErrorCode::Internal,
            "document content expected",
        )),
    }
}

/// Template jobs become HTML laid out on the template's page and print like
/// HTML. Without `paper`/`paperSize` the template's page size is the paper
/// (a continuous template takes the printer's roll). With `raster_dpi`,
/// barcode modules are whole printer dots.
fn prepare_template(
    template: &crate::template::PrintTemplate,
    data: Option<serde_json::Value>,
    options: Option<PrintOptions>,
    capabilities: &Capabilities,
    copies: u16,
    raster_dpi: Option<u16>,
) -> Result<PreparedDocument, AgentError> {
    let mut options = options.unwrap_or_default();
    if options.header.is_some() || options.footer.is_some() || options.margins_mm.is_some() {
        return Err(bad_request(
            "options.header, options.footer and options.marginsMm are only supported for html jobs",
        ));
    }
    crate::template::validate(template)?;
    if options.paper.is_none() && options.paper_size.is_none() {
        let width_mm = template.page.width_mm as f32;
        match template.page.height_mm {
            Some(height_mm) => {
                options.paper_size = Some(crate::model::PaperSize {
                    width_mm,
                    height_mm: height_mm as f32,
                });
            }
            None => {
                let rolls = || capabilities.papers.iter().filter(|p| is_continuous(p));
                let roll = rolls()
                    .find(|p| (p.width_mm - width_mm).abs() <= PAPER_TOLERANCE_MM)
                    .or_else(|| rolls().next())
                    .ok_or_else(|| {
                        unsupported_option(
                            "the template is for a continuous roll but this printer has no roll paper; \
                             give the template a page height or set options.paperSize",
                        )
                    })?;
                options.paper = Some(roll.id.clone());
            }
        }
    }
    let settings = resolve_settings(&options, capabilities, copies)?;
    let page = html_page(&settings, capabilities);
    let html = crate::template::render_html(template, data.as_ref(), page, raster_dpi)?;
    crate::job::check_size(html.len())?;
    let continuous = continuous_paper(&settings, capabilities);
    let pad_mm = template_pad_mm(page.height_mm);
    Ok(PreparedDocument::Html {
        html,
        page,
        settings,
        halftone: options.halftone.unwrap_or_default(),
        chrome: None,
        continuous,
        pad_mm,
    })
}

/// Validates `options.header`, `options.footer` and `options.marginsMm` for
/// an HTML page of `page` (the full page, orientation applied).
///
/// Errors: `bad_request` for snippets over [`MAX_CHROME_BYTES`] or margins
/// outside 0..=100 mm or leaving less than 10 mm of body;
/// `unsupported_option` for a header or footer on a continuous roll, which
/// has no fixed page bottom.
fn html_chrome(
    options: &PrintOptions,
    page: &HtmlPage,
    continuous: bool,
) -> Result<Option<HtmlChrome>, AgentError> {
    let snippet = |value: &Option<String>| {
        value
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned)
    };
    let header = snippet(&options.header);
    let footer = snippet(&options.footer);
    for (name, snippet) in [("header", &header), ("footer", &footer)] {
        if snippet
            .as_ref()
            .is_some_and(|text| text.len() > MAX_CHROME_BYTES)
        {
            return Err(bad_request(format!(
                "options.{name} must be at most {} KiB",
                MAX_CHROME_BYTES / 1024
            )));
        }
    }
    if header.is_none() && footer.is_none() && options.margins_mm.is_none() {
        return Ok(None);
    }
    if continuous && (header.is_some() || footer.is_some()) {
        return Err(unsupported_option(
            "options.header and options.footer need a page with a fixed height; \
             this printer prints on a continuous roll",
        ));
    }
    let margins = options.margins_mm.unwrap_or(Margins {
        top: if header.is_some() {
            DEFAULT_CHROME_MARGIN_MM
        } else {
            0.0
        },
        right: 0.0,
        bottom: if footer.is_some() {
            DEFAULT_CHROME_MARGIN_MM
        } else {
            0.0
        },
        left: 0.0,
    });
    for (name, value) in [
        ("top", margins.top),
        ("right", margins.right),
        ("bottom", margins.bottom),
        ("left", margins.left),
    ] {
        if !value.is_finite() || !(0.0..=100.0).contains(&value) {
            return Err(bad_request(format!(
                "options.marginsMm.{name} must be 0 to 100 mm (got {value})"
            )));
        }
    }
    let body_width = page.width_mm - margins.left - margins.right;
    let body_height = page.height_mm - margins.top - margins.bottom;
    if body_width < MIN_BODY_MM || body_height < MIN_BODY_MM {
        return Err(bad_request(format!(
            "options.marginsMm leaves a {body_width} x {body_height} mm body; at least {MIN_BODY_MM} mm are needed on each side"
        )));
    }
    Ok(Some(HtmlChrome {
        header,
        footer,
        margins,
    }))
}

/// Renders prepared HTML to PDF: the body on the page minus the margins,
/// the header and footer overlaid in the margin bands, and continuous pages
/// cropped to their content.
///
/// Errors: `html_unavailable` without a renderer, `render_failed` when the
/// renderer fails or returns something other than a PDF.
pub(crate) fn render_html(
    renderer: Option<&dyn HtmlRenderer>,
    source: &str,
    page: HtmlPage,
    chrome: Option<&HtmlChrome>,
    continuous: bool,
    pad_mm: f32,
) -> Result<Vec<u8>, AgentError> {
    let renderer = renderer.ok_or_else(html_unavailable)?;
    // Templates render on a slightly taller page so that a `.page` block of
    // exactly the page height does not spill a blank page in WebKit.
    let render_page = HtmlPage {
        width_mm: page.width_mm,
        height_mm: page.height_mm + pad_mm,
    };
    let render = |html: &str, page: HtmlPage| -> Result<Vec<u8>, AgentError> {
        let pdf = renderer
            .render(html, page, crate::queue::HTML_RENDER_TIMEOUT)
            .map_err(|err| {
                if err.code == ErrorCode::RenderFailed {
                    err
                } else {
                    AgentError::new(ErrorCode::RenderFailed, err.message)
                }
            })?;
        if !pdf.starts_with(b"%PDF-") {
            return Err(AgentError::new(
                ErrorCode::RenderFailed,
                "the HTML renderer did not return a PDF document",
            ));
        }
        Ok(pdf)
    };
    let pdf = match chrome {
        Some(chrome) => {
            let body = render(source, chrome.body_page(render_page))?;
            let pages = pdf_post::page_count(&body)?;
            let overlay = render(
                &pdf_post::chrome_html(render_page, chrome, pages),
                render_page,
            )?;
            pdf_post::compose_chrome(&body, &overlay, &chrome.margins)?
        }
        None => render(source, render_page)?,
    };
    let pdf = if pad_mm > 0.0 {
        pdf_post::crop_top(&pdf, f64::from(page.height_mm))?
    } else {
        pdf
    };
    if continuous {
        // Cropping also drops trailing blank pages, which WebKit engines
        // add after a block that fills a page exactly.
        pdf_post::crop_continuous(&pdf)
    } else {
        pdf_post::trim_trailing_blank_pages(&pdf)
    }
}

pub(crate) fn html_unavailable() -> AgentError {
    AgentError::new(
        ErrorCode::HtmlUnavailable,
        "HTML rendering is not available on this computer",
    )
}

/// Resolves print options against the printer's capabilities.
pub(crate) fn resolve_settings(
    options: &PrintOptions,
    capabilities: &Capabilities,
    copies: u16,
) -> Result<DocumentSettings, AgentError> {
    let paper = resolve_paper(options, capabilities)?;
    if matches!(options.duplex, Some(Duplex::LongEdge | Duplex::ShortEdge)) && !capabilities.duplex
    {
        return Err(unsupported_option(
            "duplex printing is not supported by this printer",
        ));
    }
    if options.color == Some(ColorMode::Color) && !capabilities.color {
        return Err(unsupported_option(
            "color printing is not supported by this printer",
        ));
    }
    if let Some(tray) = &options.tray
        && !capabilities.trays.iter().any(|t| &t.id == tray)
    {
        return Err(unsupported_option(format!(
            "tray {tray:?} is not supported by this printer"
        )));
    }
    let pages = match &options.pages {
        Some(spec) => Some(parse_pages(spec)?),
        None => None,
    };
    Ok(DocumentSettings {
        paper,
        orientation: options.orientation,
        duplex: options.duplex,
        color: options.color,
        scale: options.scale.unwrap_or_default(),
        pages,
        tray: options.tray.clone(),
        copies,
    })
}

fn resolve_paper(
    options: &PrintOptions,
    capabilities: &Capabilities,
) -> Result<PaperChoice, AgentError> {
    match (&options.paper, &options.paper_size) {
        (Some(_), Some(_)) => Err(bad_request(
            "options.paper and options.paperSize cannot both be set",
        )),
        (Some(id), None) => {
            if capabilities.papers.iter().any(|p| &p.id == id) {
                Ok(PaperChoice::Id(id.clone()))
            } else {
                Err(unsupported_option(format!(
                    "paper {id:?} is not supported by this printer"
                )))
            }
        }
        (None, Some(size)) => {
            if !size.width_mm.is_finite()
                || !size.height_mm.is_finite()
                || size.width_mm <= 0.0
                || size.height_mm <= 0.0
            {
                return Err(bad_request("options.paperSize dimensions must be positive"));
            }
            let width_matches =
                |p: &Paper| (p.width_mm - size.width_mm).abs() <= PAPER_TOLERANCE_MM;
            if let Some(paper) = capabilities.papers.iter().find(|p| {
                width_matches(p)
                    && !is_continuous(p)
                    && (p.height_mm - size.height_mm).abs() <= PAPER_TOLERANCE_MM
            }) {
                return Ok(PaperChoice::Id(paper.id.clone()));
            }
            // A roll takes any length; the size sets the HTML page length.
            if let Some(paper) = capabilities
                .papers
                .iter()
                .find(|p| width_matches(p) && is_continuous(p))
            {
                return Ok(PaperChoice::Custom {
                    width_mm: paper.width_mm,
                    height_mm: size.height_mm,
                });
            }
            if capabilities.custom_paper {
                Ok(PaperChoice::Custom {
                    width_mm: size.width_mm,
                    height_mm: size.height_mm,
                })
            } else {
                Err(unsupported_option(format!(
                    "paper size {} x {} mm is not supported by this printer",
                    size.width_mm, size.height_mm
                )))
            }
        }
        (None, None) => Ok(PaperChoice::DriverDefault),
    }
}

/// Continuous rolls are reported as papers of height 0.
fn is_continuous(paper: &Paper) -> bool {
    paper.height_mm <= 0.0
}

fn parse_pages(spec: &str) -> Result<Vec<RangeInclusive<u32>>, AgentError> {
    let mut ranges = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(invalid_page_range("pages contains an empty range"));
        }
        let range = match part.split_once('-') {
            Some((start, end)) => {
                let start = parse_page_number(start)?;
                let end = parse_page_number(end)?;
                if end < start {
                    return Err(invalid_page_range(format!(
                        "page range {start}-{end} is reversed"
                    )));
                }
                start..=end
            }
            None => {
                let page = parse_page_number(part)?;
                page..=page
            }
        };
        if *range.end() > MAX_PAGES {
            return Err(too_many_pages(format!("pages must not exceed {MAX_PAGES}")));
        }
        ranges.push(range);
    }
    ranges.sort_by_key(|range| *range.start());
    let mut merged: Vec<RangeInclusive<u32>> = Vec::new();
    for range in ranges {
        if let Some(last) = merged.last_mut()
            && *range.start() <= *last.end()
        {
            let end = (*last.end()).max(*range.end());
            *last = *last.start()..=end;
            continue;
        }
        merged.push(range);
    }
    let total: u64 = merged
        .iter()
        .map(|range| u64::from(*range.end() - *range.start() + 1))
        .sum();
    if total > u64::from(MAX_PAGES) {
        return Err(too_many_pages(format!(
            "at most {MAX_PAGES} pages can be selected"
        )));
    }
    Ok(merged)
}

fn parse_page_number(raw: &str) -> Result<u32, AgentError> {
    let raw = raw.trim();
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid_page_range(format!("invalid page number {raw:?}")));
    }
    let page: u32 = raw
        .parse()
        .map_err(|_| invalid_page_range(format!("invalid page number {raw:?}")))?;
    if page == 0 {
        return Err(invalid_page_range("pages are 1-based"));
    }
    Ok(page)
}

/// The resolved paper in millimetres; `None` for a continuous roll, whose
/// length follows the content.
fn resolved_paper_dims(
    settings: &DocumentSettings,
    capabilities: &Capabilities,
) -> (f32, Option<f32>) {
    let paper = |p: &Paper| (p.width_mm, (!is_continuous(p)).then_some(p.height_mm));
    let fallback = (DEFAULT_PAGE_MM.0, Some(DEFAULT_PAGE_MM.1));
    match &settings.paper {
        PaperChoice::Custom {
            width_mm,
            height_mm,
        } => (*width_mm, Some(*height_mm)),
        PaperChoice::Id(id) => capabilities
            .papers
            .iter()
            .find(|p| &p.id == id)
            .map(paper)
            .unwrap_or(fallback),
        PaperChoice::DriverDefault => capabilities
            .default_paper
            .as_ref()
            .and_then(|id| capabilities.papers.iter().find(|p| &p.id == id))
            .or_else(|| capabilities.papers.first())
            .map(paper)
            .unwrap_or(fallback),
    }
}

/// Whether the resolved paper is a continuous roll (no page height).
pub(crate) fn continuous_paper(settings: &DocumentSettings, capabilities: &Capabilities) -> bool {
    resolved_paper_dims(settings, capabilities).1.is_none()
}

/// The page a preview or thumbnail is drawn on: the resolved paper with
/// `orientation` applied (a landscape page is wider than tall); a
/// continuous roll takes its content's height.
pub(crate) fn preview_page(settings: &DocumentSettings, capabilities: &Capabilities) -> TargetPage {
    let (width_mm, height_mm) = resolved_paper_dims(settings, capabilities);
    match height_mm {
        Some(height_mm) => {
            let (width_mm, height_mm) = if settings.orientation == Some(Orientation::Landscape) {
                (height_mm, width_mm)
            } else {
                (width_mm, height_mm)
            };
            TargetPage {
                width_mm,
                height_mm: Some(height_mm),
            }
        }
        None => TargetPage {
            width_mm,
            height_mm: None,
        },
    }
}

fn html_page(settings: &DocumentSettings, capabilities: &Capabilities) -> HtmlPage {
    let (width_mm, height_mm) = resolved_paper_dims(settings, capabilities);
    let dimensions = (width_mm, height_mm.unwrap_or(CONTINUOUS_HTML_PAGE_MM));
    let (width_mm, height_mm) = if settings.orientation == Some(Orientation::Landscape) {
        (dimensions.1, dimensions.0)
    } else {
        dimensions
    };
    HtmlPage {
        width_mm,
        height_mm,
    }
}

fn decode(data: &str) -> Result<Vec<u8>, AgentError> {
    STANDARD
        .decode(data)
        .map_err(|err| AgentError::new(ErrorCode::InvalidBase64, format!("content.data: {err}")))
}

fn validate_pdf(bytes: &[u8]) -> Result<(), AgentError> {
    if !bytes.starts_with(b"%PDF-") {
        return Err(invalid_document("the PDF data must start with %PDF-"));
    }
    if !bytes.windows(5).any(|window| window == b"%%EOF") {
        return Err(invalid_document("the PDF data is truncated (no %%EOF)"));
    }
    Ok(())
}

fn validate_image(bytes: &[u8]) -> Result<(), AgentError> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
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
    let (width, height) = reader
        .into_dimensions()
        .map_err(|err| invalid_document(format!("cannot read the image dimensions: {err}")))?;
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
    Ok(())
}

/// A single-page A4 PDF with a title and a horizontal rule, for printer tests.
pub(crate) fn test_page_pdf() -> Vec<u8> {
    let stream =
        "0.5 w\r\n72 720 m 523 720 l S\r\nBT /F1 24 Tf 72 690 Td (oneosx Print Agent) Tj ET\r\n";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_owned(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
    ];
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
    }
    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn empty_content() -> AgentError {
    AgentError::new(ErrorCode::EmptyContent, "the job content is empty")
}

fn bad_request(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::BadRequest, message)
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

fn unsupported_option(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::UnsupportedOption, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Paper, PaperSize, Scale, Tray};

    fn capabilities() -> Capabilities {
        Capabilities {
            documents: true,
            papers: vec![Paper {
                id: "a4".to_owned(),
                name: "A4".to_owned(),
                width_mm: 210.0,
                height_mm: 297.0,
            }],
            default_paper: Some("a4".to_owned()),
            custom_paper: true,
            trays: vec![Tray {
                id: "auto".to_owned(),
                name: "Automatic".to_owned(),
            }],
            duplex: true,
            color: false,
            dpi: Some(300),
        }
    }

    fn settings(options: PrintOptions) -> Result<DocumentSettings, AgentError> {
        resolve_settings(&options, &capabilities(), 2)
    }

    #[test]
    fn defaults_resolve_to_driver_defaults() {
        let s = settings(PrintOptions::default()).unwrap();
        assert_eq!(s.paper, PaperChoice::DriverDefault);
        assert_eq!(s.orientation, None);
        assert_eq!(s.duplex, None);
        assert_eq!(s.color, None);
        assert_eq!(s.scale, Scale::Actual);
        assert_eq!(s.pages, None);
        assert_eq!(s.tray, None);
        assert_eq!(s.copies, 2);
    }

    #[test]
    fn paper_is_resolved_by_id_or_size() {
        let s = settings(PrintOptions {
            paper: Some("a4".to_owned()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.paper, PaperChoice::Id("a4".to_owned()));

        let s = settings(PrintOptions {
            paper_size: Some(PaperSize {
                width_mm: 210.4,
                height_mm: 296.6,
            }),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.paper, PaperChoice::Id("a4".to_owned()));

        let s = settings(PrintOptions {
            paper_size: Some(PaperSize {
                width_mm: 100.0,
                height_mm: 150.0,
            }),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            s.paper,
            PaperChoice::Custom {
                width_mm: 100.0,
                height_mm: 150.0
            }
        );
    }

    #[test]
    fn unsupported_options_are_refused() {
        let err = settings(PrintOptions {
            paper: Some("a3".to_owned()),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedOption);

        let mut caps = capabilities();
        caps.custom_paper = false;
        let err = resolve_settings(
            &PrintOptions {
                paper_size: Some(PaperSize {
                    width_mm: 100.0,
                    height_mm: 150.0,
                }),
                ..Default::default()
            },
            &caps,
            1,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedOption);

        for options in [
            PrintOptions {
                paper: Some("a4".to_owned()),
                paper_size: Some(PaperSize {
                    width_mm: 210.0,
                    height_mm: 297.0,
                }),
                ..Default::default()
            },
            PrintOptions {
                tray: Some("manual".to_owned()),
                ..Default::default()
            },
        ] {
            let err = settings(options).unwrap_err();
            assert!(
                matches!(
                    err.code,
                    ErrorCode::BadRequest | ErrorCode::UnsupportedOption
                ),
                "{err:?}"
            );
        }

        let err = settings(PrintOptions {
            color: Some(ColorMode::Color),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedOption);
    }

    #[test]
    fn page_ranges_are_parsed_sorted_and_merged() {
        let parse = |spec: &str| {
            settings(PrintOptions {
                pages: Some(spec.to_owned()),
                ..Default::default()
            })
            .unwrap()
            .pages
            .unwrap()
        };
        assert_eq!(parse("1-3,5"), vec![1..=3, 5..=5]);
        assert_eq!(parse("5,1-3"), vec![1..=3, 5..=5]);
        assert_eq!(parse("2-4,3-5"), vec![2..=5]);
        for bad in ["", "0", "3-2", "a", "1-", "1-2-3"] {
            let err = settings(PrintOptions {
                pages: Some(bad.to_owned()),
                ..Default::default()
            })
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidPageRange, "{bad:?}");
        }
        let err = settings(PrintOptions {
            pages: Some(format!("1-{}", MAX_PAGES + 1)),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::TooManyPages);
    }

    #[test]
    fn document_content_is_validated() {
        let pdf = test_page_pdf();
        assert!(pdf.starts_with(b"%PDF-"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        let prepared = prepare(
            JobContent::Pdf {
                data: STANDARD.encode(&pdf),
            },
            None,
            &capabilities(),
            1,
            None,
        )
        .unwrap();
        assert!(matches!(
            prepared,
            PreparedDocument::Document {
                document: Document::Pdf(_),
                ..
            }
        ));

        let err = prepare(
            JobContent::Pdf {
                data: STANDARD.encode(b"not a pdf"),
            },
            None,
            &capabilities(),
            1,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidDocument);

        let err = prepare(
            JobContent::Image {
                data: STANDARD.encode(b"not an image"),
            },
            None,
            &capabilities(),
            1,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidDocument);

        let err = prepare(
            JobContent::Html {
                html: "   ".to_owned(),
            },
            None,
            &capabilities(),
            1,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::EmptyContent);
    }

    fn raw(height_mm: Option<f32>) -> Capabilities {
        crate::printers::raw_capabilities(&crate::model::PrinterProfile {
            media: Some(crate::model::Media {
                width_mm: 100.0,
                height_mm,
                gap_mm: 0.0,
            }),
            ..Default::default()
        })
    }

    fn size(width_mm: f32, height_mm: f32) -> PrintOptions {
        PrintOptions {
            paper_size: Some(PaperSize {
                width_mm,
                height_mm,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn raw_printers_accept_only_their_media() {
        let labels = raw(Some(150.0));
        let resolve = |options: PrintOptions| resolve_settings(&options, &labels, 1);
        assert_eq!(
            resolve(PrintOptions::default()).unwrap().paper,
            PaperChoice::DriverDefault
        );
        let by_id = PrintOptions {
            paper: Some("media".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            resolve(by_id).unwrap().paper,
            PaperChoice::Id("media".to_owned())
        );
        assert_eq!(
            resolve(size(100.8, 149.2)).unwrap().paper,
            PaperChoice::Id("media".to_owned())
        );
        let refused = [
            PrintOptions {
                paper: Some("a4".to_owned()),
                ..Default::default()
            },
            size(100.0, 151.5),
            size(60.0, 150.0),
            PrintOptions {
                duplex: Some(Duplex::LongEdge),
                ..Default::default()
            },
            PrintOptions {
                color: Some(ColorMode::Color),
                ..Default::default()
            },
            PrintOptions {
                tray: Some("auto".to_owned()),
                ..Default::default()
            },
        ];
        for options in refused {
            assert_eq!(
                resolve(options.clone()).unwrap_err().code,
                ErrorCode::UnsupportedOption,
                "{options:?}"
            );
        }
        // Settings that every printer has are fine.
        let plain = PrintOptions {
            duplex: Some(Duplex::Simplex),
            color: Some(ColorMode::Monochrome),
            scale: Some(Scale::Fit),
            halftone: Some(Halftone::Dither),
            ..Default::default()
        };
        assert!(resolve(plain).is_ok());
    }

    #[test]
    fn rolls_take_any_length_and_size_html_pages() {
        let roll = raw(None);
        let custom = resolve_settings(&size(100.0, 120.0), &roll, 1).unwrap();
        assert_eq!(
            custom.paper,
            PaperChoice::Custom {
                width_mm: 100.0,
                height_mm: 120.0
            }
        );
        assert_eq!(
            resolve_settings(&size(80.0, 120.0), &roll, 1)
                .unwrap_err()
                .code,
            ErrorCode::UnsupportedOption
        );
        let html = |options| match prepare(
            JobContent::Html {
                html: "<p>receipt</p>".to_owned(),
            },
            Some(options),
            &roll,
            1,
            None,
        )
        .unwrap()
        {
            PreparedDocument::Html { page, .. } => (page.width_mm, page.height_mm),
            PreparedDocument::Document { .. } => panic!("expected html"),
        };
        assert_eq!(html(size(100.0, 120.0)), (100.0, 120.0));
        assert_eq!(
            html(PrintOptions::default()),
            (100.0, CONTINUOUS_HTML_PAGE_MM)
        );
    }

    #[test]
    fn halftone_defaults_to_threshold() {
        let prepared = |options| match prepare(
            JobContent::Pdf {
                data: STANDARD.encode(test_page_pdf()),
            },
            options,
            &capabilities(),
            1,
            None,
        )
        .unwrap()
        {
            PreparedDocument::Document { halftone, .. } => halftone,
            PreparedDocument::Html { .. } => panic!("expected a document"),
        };
        assert_eq!(prepared(None), Halftone::Threshold);
        assert_eq!(
            prepared(Some(PrintOptions {
                halftone: Some(Halftone::Dither),
                ..Default::default()
            })),
            Halftone::Dither
        );
    }

    #[test]
    fn html_uses_the_resolved_paper() {
        let prepared = prepare(
            JobContent::Html {
                html: "<p>hi</p>".to_owned(),
            },
            Some(PrintOptions {
                paper: Some("a4".to_owned()),
                orientation: Some(Orientation::Landscape),
                ..Default::default()
            }),
            &capabilities(),
            1,
            None,
        )
        .unwrap();
        let PreparedDocument::Html { page, .. } = prepared else {
            panic!("expected html");
        };
        assert_eq!(page.width_mm, 297.0);
        assert_eq!(page.height_mm, 210.0);
    }

    fn margins(top: f32, right: f32, bottom: f32, left: f32) -> Margins {
        Margins {
            top,
            right,
            bottom,
            left,
        }
    }

    fn html_with(options: PrintOptions) -> Result<PreparedDocument, AgentError> {
        prepare(
            JobContent::Html {
                html: "<p>hi</p>".to_owned(),
            },
            Some(options),
            &capabilities(),
            1,
            None,
        )
    }

    #[test]
    fn header_and_footer_are_only_for_html() {
        let err = prepare(
            JobContent::Pdf {
                data: STANDARD.encode(test_page_pdf()),
            },
            Some(PrintOptions {
                header: Some("<b>h</b>".to_owned()),
                ..Default::default()
            }),
            &capabilities(),
            1,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        let err = prepare(
            JobContent::Image {
                data: STANDARD.encode(b"not an image"),
            },
            Some(PrintOptions {
                margins_mm: Some(margins(5.0, 5.0, 5.0, 5.0)),
                ..Default::default()
            }),
            &capabilities(),
            1,
            None,
        )
        .unwrap_err();
        // Validated before the image is decoded.
        assert_eq!(err.code, ErrorCode::BadRequest);
    }

    #[test]
    fn html_chrome_defaults_and_margins_are_validated() {
        // No header, footer or margins: no chrome.
        let PreparedDocument::Html { chrome, .. } = html_with(PrintOptions::default()).unwrap()
        else {
            panic!("expected html");
        };
        assert!(chrome.is_none());

        // A header defaults to a 15 mm top margin, a footer to 15 mm at
        // the bottom; the body is laid out inside.
        let PreparedDocument::Html { page, chrome, .. } = html_with(PrintOptions {
            header: Some("<b>head</b>".to_owned()),
            footer: Some("<i>foot</i>".to_owned()),
            ..Default::default()
        })
        .unwrap() else {
            panic!("expected html");
        };
        let chrome = chrome.unwrap();
        assert_eq!(chrome.header.as_deref(), Some("<b>head</b>"));
        assert_eq!(chrome.footer.as_deref(), Some("<i>foot</i>"));
        assert_eq!(chrome.margins, margins(15.0, 0.0, 15.0, 0.0));
        assert_eq!(
            chrome.body_page(page),
            HtmlPage {
                width_mm: 210.0,
                height_mm: 267.0
            }
        );

        // Explicit margins win.
        let PreparedDocument::Html { page, chrome, .. } = html_with(PrintOptions {
            header: Some("<b>head</b>".to_owned()),
            margins_mm: Some(margins(20.0, 10.0, 5.0, 15.0)),
            ..Default::default()
        })
        .unwrap() else {
            panic!("expected html");
        };
        let chrome = chrome.unwrap();
        assert_eq!(chrome.margins, margins(20.0, 10.0, 5.0, 15.0));
        assert_eq!(chrome.body_page(page).width_mm, 185.0);
        assert_eq!(chrome.body_page(page).height_mm, 272.0);

        // A blank header counts as none.
        let PreparedDocument::Html { chrome, .. } = html_with(PrintOptions {
            header: Some("  ".to_owned()),
            ..Default::default()
        })
        .unwrap() else {
            panic!("expected html");
        };
        assert!(chrome.is_none());

        // Snippets over 64 KiB are refused.
        let long = "x".repeat(MAX_CHROME_BYTES + 1);
        for options in [
            PrintOptions {
                header: Some(long.clone()),
                ..Default::default()
            },
            PrintOptions {
                footer: Some(long),
                ..Default::default()
            },
        ] {
            assert_eq!(html_with(options).unwrap_err().code, ErrorCode::BadRequest);
        }
        // Margins must be 0..=100 mm and finite.
        for bad in [
            margins(101.0, 0.0, 0.0, 0.0),
            margins(0.0, -1.0, 0.0, 0.0),
            margins(0.0, 0.0, f32::NAN, 0.0),
        ] {
            let err = html_with(PrintOptions {
                margins_mm: Some(bad),
                ..Default::default()
            })
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::BadRequest, "{bad:?}");
        }
        // The body must keep at least 10 mm on each side.
        let err = html_with(PrintOptions {
            margins_mm: Some(margins(0.0, 105.0, 0.0, 105.0)),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert!(err.message.contains("10"), "{}", err.message);
    }

    #[test]
    fn headers_need_a_fixed_page_height() {
        let roll = raw(None);
        let err = prepare(
            JobContent::Html {
                html: "<p>receipt</p>".to_owned(),
            },
            Some(PrintOptions {
                header: Some("<b>head</b>".to_owned()),
                ..Default::default()
            }),
            &roll,
            1,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedOption);

        // Margins alone are fine on a roll.
        let PreparedDocument::Html {
            page,
            chrome,
            continuous,
            ..
        } = prepare(
            JobContent::Html {
                html: "<p>receipt</p>".to_owned(),
            },
            Some(PrintOptions {
                margins_mm: Some(margins(5.0, 5.0, 5.0, 5.0)),
                ..Default::default()
            }),
            &roll,
            1,
            None,
        )
        .unwrap()
        else {
            panic!("expected html");
        };
        assert!(continuous);
        assert_eq!(page.height_mm, CONTINUOUS_HTML_PAGE_MM);
        assert_eq!(page.height_mm, 1000.0);
        let body = chrome.unwrap().body_page(page);
        assert_eq!(body.width_mm, 90.0);
        assert_eq!(body.height_mm, 990.0);
    }

    #[test]
    fn html_on_a_continuous_roll_is_cropped_to_its_content() {
        use crate::pdf_post::testing::{page_pdf, rect};
        use std::time::Duration;
        struct RollHtml;
        impl HtmlRenderer for RollHtml {
            fn render(
                &self,
                _html: &str,
                page: HtmlPage,
                _timeout: Duration,
            ) -> Result<Vec<u8>, AgentError> {
                Ok(page_pdf(
                    f64::from(page.width_mm),
                    f64::from(page.height_mm),
                    &rect(10.0, 10.0, 10.0, 10.0, f64::from(page.height_mm)),
                ))
            }
        }
        let page = HtmlPage {
            width_mm: 80.0,
            height_mm: CONTINUOUS_HTML_PAGE_MM,
        };
        let pdf = render_html(Some(&RollHtml), "<p>receipt</p>", page, None, true, 0.0).unwrap();
        let document = lopdf::Document::load_mem(&pdf).unwrap();
        let page_id = *document.get_pages().values().next().unwrap();
        let media = document
            .get_dictionary(page_id)
            .unwrap()
            .get(b"MediaBox")
            .unwrap()
            .as_array()
            .unwrap();
        let height_mm =
            (media[3].as_float_f64().unwrap() - media[1].as_float_f64().unwrap()) * 25.4 / 72.0;
        assert!((height_mm - 22.0).abs() < 0.8, "{height_mm}");

        // Fixed pages are not cropped.
        let page = HtmlPage {
            width_mm: 210.0,
            height_mm: 297.0,
        };
        let pdf = render_html(Some(&RollHtml), "<p>page</p>", page, None, false, 0.0).unwrap();
        let document = lopdf::Document::load_mem(&pdf).unwrap();
        let page_id = *document.get_pages().values().next().unwrap();
        let media = document
            .get_dictionary(page_id)
            .unwrap()
            .get(b"MediaBox")
            .unwrap()
            .as_array()
            .unwrap();
        let height_mm =
            (media[3].as_float_f64().unwrap() - media[1].as_float_f64().unwrap()) * 25.4 / 72.0;
        assert!((height_mm - 297.0).abs() < 0.01, "{height_mm}");
    }

    #[test]
    fn templates_render_on_a_taller_page_and_are_cropped_back() {
        use crate::pdf_post::testing::{page_pdf, rect};
        use std::sync::Mutex;
        use std::time::Duration;
        struct PaddedHtml {
            seen: Mutex<Vec<HtmlPage>>,
        }
        impl HtmlRenderer for PaddedHtml {
            fn render(
                &self,
                _html: &str,
                page: HtmlPage,
                _timeout: Duration,
            ) -> Result<Vec<u8>, AgentError> {
                self.seen.lock().unwrap().push(page);
                Ok(page_pdf(
                    f64::from(page.width_mm),
                    f64::from(page.height_mm),
                    &rect(5.0, 5.0, 10.0, 10.0, f64::from(page.height_mm)),
                ))
            }
        }
        assert_eq!(template_pad_mm(40.0), 1.0);
        assert_eq!(template_pad_mm(297.0), 2.0);
        assert_eq!(template_pad_mm(1000.0), 5.0);

        let renderer = PaddedHtml {
            seen: Mutex::new(Vec::new()),
        };
        let page = HtmlPage {
            width_mm: 60.0,
            height_mm: 40.0,
        };
        let pdf = render_html(Some(&renderer), "<p>x</p>", page, None, false, 1.0).unwrap();
        // The renderer got the taller page.
        let seen = renderer.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].width_mm, 60.0);
        assert_eq!(seen[0].height_mm, 41.0);
        // The PDF is cropped back to the template's height, top-aligned.
        let document = lopdf::Document::load_mem(&pdf).unwrap();
        let page_id = *document.get_pages().values().next().unwrap();
        let media = document
            .get_dictionary(page_id)
            .unwrap()
            .get(b"MediaBox")
            .unwrap()
            .as_array()
            .unwrap();
        let top = media[3].as_float_f64().unwrap() * 25.4 / 72.0;
        let height_mm =
            (media[3].as_float_f64().unwrap() - media[1].as_float_f64().unwrap()) * 25.4 / 72.0;
        assert!((height_mm - 40.0).abs() < 0.01, "{height_mm}");
        assert!((top - 41.0).abs() < 0.01, "{top}");
    }
}

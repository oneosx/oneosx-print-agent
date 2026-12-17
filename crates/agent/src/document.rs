//! Document content validation and print option resolution.

use std::io::Cursor;
use std::ops::RangeInclusive;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::error::{AgentError, ErrorCode};
use crate::job::JobContent;
use crate::model::{Capabilities, ColorMode, Duplex, Halftone, Orientation, Paper, PrintOptions};
use crate::render::HtmlPage;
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
/// Page length HTML is laid out on for continuous rolls when the job gives
/// no `paperSize`; each page becomes one piece of the roll.
pub(crate) const CONTINUOUS_HTML_PAGE_MM: f32 = 297.0;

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
        page: HtmlPage,
        settings: DocumentSettings,
        halftone: Halftone,
    },
}

/// Validates document content and resolves `options` against `capabilities`.
pub(crate) fn prepare(
    content: JobContent,
    options: Option<PrintOptions>,
    capabilities: &Capabilities,
    copies: u16,
) -> Result<PreparedDocument, AgentError> {
    let options = options.unwrap_or_default();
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
            Ok(PreparedDocument::Html {
                html,
                page,
                settings,
                halftone,
            })
        }
        _ => Err(AgentError::new(
            ErrorCode::Internal,
            "document content expected",
        )),
    }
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

fn html_page(settings: &DocumentSettings, capabilities: &Capabilities) -> HtmlPage {
    let size = |p: &Paper| {
        if is_continuous(p) {
            (p.width_mm, CONTINUOUS_HTML_PAGE_MM)
        } else {
            (p.width_mm, p.height_mm)
        }
    };
    let dimensions = match &settings.paper {
        PaperChoice::Custom {
            width_mm,
            height_mm,
        } => (*width_mm, *height_mm),
        PaperChoice::Id(id) => capabilities
            .papers
            .iter()
            .find(|p| &p.id == id)
            .map(size)
            .unwrap_or(DEFAULT_PAGE_MM),
        PaperChoice::DriverDefault => capabilities
            .default_paper
            .as_ref()
            .and_then(|id| capabilities.papers.iter().find(|p| &p.id == id))
            .or_else(|| capabilities.papers.first())
            .map(size)
            .unwrap_or(DEFAULT_PAGE_MM),
    };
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
        )
        .unwrap();
        let PreparedDocument::Html { page, .. } = prepared else {
            panic!("expected html");
        };
        assert_eq!(page.width_mm, 297.0);
        assert_eq!(page.height_mm, 210.0);
    }
}

//! The calibration page: a generated one-page PDF that shows where and how
//! large a printer puts content, printed through the normal document path
//! with the printer's calibration so its effect is visible.
//!
//! Content, in millimetres from the page's top-left corner, black on white:
//! - rulers along the top and left edges, starting at the edge: ticks every
//!   1 mm (1.5 mm long), 5 mm (2.5 mm) and 10 mm (4 mm), numbered every
//!   10 mm;
//! - crosshairs (6 mm arms) centred 10 mm from each corner;
//! - a 50 x 30 mm reference rectangle centred on the page, with the text
//!   `oneosx calibration <W>x<H> mm dpi <N>` centred inside it.
//!
//! The page is the loaded media for RAW printers (continuous rolls get an
//! 80 mm long page; the trailing blank is trimmed when printing) and the
//! default paper for every other printer (A4 when it reports none). Only
//! the built-in Helvetica font is used.

use std::io::Write as _;

use lopdf::{Document, Object, Stream, dictionary};

use crate::error::{AgentError, ErrorCode};
use crate::model::Capabilities;
use crate::printers::{self, NetworkProtocol, Printer, PrinterKind};

/// Page length on continuous rolls.
const ROLL_PAGE_HEIGHT_MM: f64 = 80.0;
/// Page used when a printer reports no default paper.
const A4_MM: (f64, f64) = (210.0, 297.0);
const RECTANGLE_MM: (f64, f64) = (50.0, 30.0);
/// Distance of the crosshair centres from the page edges.
const CROSSHAIR_INSET_MM: f64 = 10.0;
const CROSSHAIR_ARM_MM: f64 = 3.0;
const LINE_MM: f64 = 0.25;
const RULER_FONT_PT: f64 = 5.0;
const LABEL_FONT_PT: f64 = 6.0;
/// Space kept between the label text and the rectangle's sides.
const LABEL_PADDING_MM: f64 = 2.0;
const POINTS_PER_MM: f64 = 72.0 / 25.4;

/// Size and resolution shown on a printer's calibration page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CalibrationPage {
    pub width_mm: f64,
    pub height_mm: f64,
    pub dpi: u16,
}

impl CalibrationPage {
    /// The page for `printer`, whose document capabilities are
    /// `capabilities`.
    ///
    /// Errors: `documents_not_supported` and `media_required` for RAW
    /// printers whose profile cannot print documents.
    pub(crate) fn for_printer(
        printer: &Printer,
        capabilities: &Capabilities,
    ) -> Result<Self, AgentError> {
        let profile = &printer.profile;
        let raw = printer.kind == PrinterKind::Network
            && printer
                .protocol
                .is_none_or(|p| matches!(p, NetworkProtocol::Raw | NetworkProtocol::Bluetooth));
        if raw {
            let media = match (printers::raw_document_error(profile), profile.media) {
                (Some(err), _) => return Err(err),
                (None, media) => media,
            };
            // Without an error the profile has media.
            if let Some(media) = media {
                return Ok(Self {
                    width_mm: f64::from(media.width_mm),
                    height_mm: media.height_mm.map_or(ROLL_PAGE_HEIGHT_MM, f64::from),
                    dpi: profile.dpi,
                });
            }
        }
        let paper = capabilities.default_paper.as_deref().and_then(|id| {
            capabilities
                .papers
                .iter()
                .find(|paper| paper.id == id && paper.width_mm > 0.0)
        });
        let (width_mm, height_mm) = match paper {
            // Height 0 is a roll.
            Some(paper) if paper.height_mm > 0.0 => {
                (f64::from(paper.width_mm), f64::from(paper.height_mm))
            }
            Some(paper) => (f64::from(paper.width_mm), ROLL_PAGE_HEIGHT_MM),
            None => A4_MM,
        };
        Ok(Self {
            width_mm,
            height_mm,
            dpi: capabilities.dpi.unwrap_or(profile.dpi),
        })
    }

    /// The text inside the reference rectangle.
    pub(crate) fn label(&self) -> String {
        format!(
            "oneosx calibration {}x{} mm dpi {}",
            Millimetres(self.width_mm),
            Millimetres(self.height_mm),
            self.dpi
        )
    }

    /// The page as a PDF. Errors: `internal` if the PDF cannot be written.
    pub(crate) fn pdf(&self) -> Result<Vec<u8>, AgentError> {
        let mut document = Document::with_version("1.4");
        let pages_id = document.new_object_id();
        let font_id = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let content_id = document.add_object(Stream::new(dictionary! {}, self.content()));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![
                0.into(),
                0.into(),
                Object::Real(self.width_mm * POINTS_PER_MM),
                Object::Real(self.height_mm * POINTS_PER_MM),
            ],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font_id },
            },
            "Contents" => content_id,
        });
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let mut out = Vec::new();
        document.save_to(&mut out).map_err(|err| {
            AgentError::new(
                ErrorCode::Internal,
                format!("cannot write the calibration page: {err}"),
            )
        })?;
        Ok(out)
    }

    /// The page content stream.
    fn content(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 * 1024);
        let mut page = Canvas {
            out: &mut out,
            height_mm: self.height_mm,
        };
        let _ = writeln!(page.out, "0 g 0 G {:.3} w 0 J", LINE_MM * POINTS_PER_MM);

        // Top ruler: ticks hang from the top edge; numbers right of the
        // 10 mm ticks, below the short ticks.
        for mm in 1..=self.width_mm.floor() as u32 {
            let x = f64::from(mm);
            page.line(x, 0.0, x, tick_length(mm));
            if mm.is_multiple_of(10) {
                page.text(x + 0.6, 3.8, RULER_FONT_PT, &mm.to_string());
            }
        }
        // Left ruler: ticks from the left edge; numbers below the 10 mm
        // ticks, right of the short ticks.
        for mm in 1..=self.height_mm.floor() as u32 {
            let y = f64::from(mm);
            page.line(0.0, y, tick_length(mm), y);
            if mm.is_multiple_of(10) {
                page.text(2.0, y + 1.8, RULER_FONT_PT, &mm.to_string());
            }
        }

        let (width, height) = (self.width_mm, self.height_mm);
        for (x, y) in [
            (CROSSHAIR_INSET_MM, CROSSHAIR_INSET_MM),
            (width - CROSSHAIR_INSET_MM, CROSSHAIR_INSET_MM),
            (CROSSHAIR_INSET_MM, height - CROSSHAIR_INSET_MM),
            (width - CROSSHAIR_INSET_MM, height - CROSSHAIR_INSET_MM),
        ] {
            page.line(x - CROSSHAIR_ARM_MM, y, x + CROSSHAIR_ARM_MM, y);
            page.line(x, y - CROSSHAIR_ARM_MM, x, y + CROSSHAIR_ARM_MM);
        }

        let (rect_width, rect_height) = RECTANGLE_MM;
        let left = (width - rect_width) / 2.0;
        let top = (height - rect_height) / 2.0;
        page.rectangle(left, top, rect_width, rect_height);

        // Centred in the rectangle; shrunk when a long size would not fit.
        let label = self.label();
        let room = rect_width - 2.0 * LABEL_PADDING_MM;
        let em_mm = helvetica_width(&label) / 1000.0 / POINTS_PER_MM;
        let size = LABEL_FONT_PT.min(room / em_mm);
        let text_width = em_mm * size;
        // Baseline below the centre by half the cap height (0.718 em).
        let baseline = top + rect_height / 2.0 + 0.718 * size / POINTS_PER_MM / 2.0;
        page.text(
            left + (rect_width - text_width) / 2.0,
            baseline,
            size,
            &label,
        );
        out
    }
}

/// Ruler tick length for the tick at `mm`.
fn tick_length(mm: u32) -> f64 {
    if mm.is_multiple_of(10) {
        4.0
    } else if mm.is_multiple_of(5) {
        2.5
    } else {
        1.5
    }
}

/// Writes drawing operators in millimetres from the top-left corner.
struct Canvas<'a> {
    out: &'a mut Vec<u8>,
    height_mm: f64,
}

impl Canvas<'_> {
    fn x(&self, mm: f64) -> f64 {
        mm * POINTS_PER_MM
    }

    fn y(&self, mm: f64) -> f64 {
        (self.height_mm - mm) * POINTS_PER_MM
    }

    fn line(&mut self, x1: f64, y1: f64, x2: f64, y2: f64) {
        let (x1, y1, x2, y2) = (self.x(x1), self.y(y1), self.x(x2), self.y(y2));
        let _ = writeln!(self.out, "{x1:.3} {y1:.3} m {x2:.3} {y2:.3} l S");
    }

    fn rectangle(&mut self, left: f64, top: f64, width: f64, height: f64) {
        let (x, y) = (self.x(left), self.y(top + height));
        let (width, height) = (width * POINTS_PER_MM, height * POINTS_PER_MM);
        let _ = writeln!(self.out, "{x:.3} {y:.3} {width:.3} {height:.3} re S");
    }

    /// `text` is ASCII without `(`, `)` or `\`: numbers and the label.
    fn text(&mut self, x: f64, baseline: f64, size_pt: f64, text: &str) {
        let (x, y) = (self.x(x), self.y(baseline));
        let _ = writeln!(
            self.out,
            "BT /F1 {size_pt:.2} Tf {x:.3} {y:.3} Td ({text}) Tj ET"
        );
    }
}

/// Advance width of ASCII `text` in Helvetica, in 1/1000 em (standard AFM
/// metrics for the characters the page uses; others count as a digit).
fn helvetica_width(text: &str) -> f64 {
    text.chars()
        .map(|c| match c {
            ' ' | '.' | 't' => 278.0,
            'i' | 'l' => 222.0,
            'r' => 333.0,
            'c' | 's' | 'x' => 500.0,
            'm' => 833.0,
            _ => 556.0,
        })
        .sum()
}

/// Millimetres with at most one decimal, without a trailing `.0`.
struct Millimetres(f64);

impl std::fmt::Display for Millimetres {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tenths = (self.0 * 10.0).round();
        if tenths % 10.0 == 0.0 {
            write!(f, "{}", tenths / 10.0)
        } else {
            write!(f, "{:.1}", tenths / 10.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        CommandLanguage, Halftone, Media, Paper, PrinterProfile, PrinterStatus, Scale,
    };
    use crate::raster::{MediaRender, media_bitmaps};
    use crate::system::Document as PrintDocument;

    fn printer(
        kind: PrinterKind,
        protocol: Option<NetworkProtocol>,
        media: Option<Media>,
    ) -> Printer {
        Printer {
            id: "p".to_owned(),
            name: "P".to_owned(),
            kind,
            is_default: false,
            status: PrinterStatus::unknown(),
            profile: PrinterProfile {
                media,
                ..PrinterProfile::default()
            },
            protocol,
            address: None,
            shared: false,
        }
    }

    fn capabilities(papers: Vec<Paper>, default_paper: Option<&str>) -> Capabilities {
        Capabilities {
            documents: true,
            papers,
            default_paper: default_paper.map(str::to_owned),
            custom_paper: false,
            trays: Vec::new(),
            duplex: false,
            color: false,
            dpi: Some(600),
        }
    }

    fn paper(id: &str, width_mm: f32, height_mm: f32) -> Paper {
        Paper {
            id: id.to_owned(),
            name: id.to_owned(),
            width_mm,
            height_mm,
        }
    }

    #[test]
    fn raw_printers_use_their_media() {
        let label = Media {
            width_mm: 76.2,
            height_mm: Some(50.0),
            gap_mm: 2.0,
        };
        let raw = printer(
            PrinterKind::Network,
            Some(NetworkProtocol::Raw),
            Some(label),
        );
        let page = CalibrationPage::for_printer(&raw, &capabilities(Vec::new(), None)).unwrap();
        assert_eq!(
            page,
            CalibrationPage {
                width_mm: f64::from(76.2f32),
                height_mm: 50.0,
                dpi: 203,
            }
        );
        assert_eq!(page.label(), "oneosx calibration 76.2x50 mm dpi 203");

        let roll = Media {
            width_mm: 80.0,
            height_mm: None,
            gap_mm: 0.0,
        };
        let raw = printer(PrinterKind::Network, Some(NetworkProtocol::Raw), Some(roll));
        let page = CalibrationPage::for_printer(&raw, &capabilities(Vec::new(), None)).unwrap();
        assert_eq!((page.width_mm, page.height_mm), (80.0, ROLL_PAGE_HEIGHT_MM));

        let bare = printer(PrinterKind::Network, Some(NetworkProtocol::Raw), None);
        let err = CalibrationPage::for_printer(&bare, &capabilities(Vec::new(), None)).unwrap_err();
        assert_eq!(err.code, ErrorCode::MediaRequired);
        let mut no_language = bare.clone();
        no_language.profile.language = CommandLanguage::None;
        no_language.profile.media = Some(label);
        let err = CalibrationPage::for_printer(&no_language, &capabilities(Vec::new(), None))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::DocumentsNotSupported);
    }

    #[test]
    fn other_printers_use_their_default_paper() {
        let system = printer(PrinterKind::System, None, None);
        let papers = vec![paper("a4", 210.0, 297.0), paper("letter", 215.9, 279.4)];
        let page =
            CalibrationPage::for_printer(&system, &capabilities(papers.clone(), Some("letter")))
                .unwrap();
        assert_eq!(page.label(), "oneosx calibration 215.9x279.4 mm dpi 600");
        // Without a usable default: A4.
        let page = CalibrationPage::for_printer(&system, &capabilities(papers, None)).unwrap();
        assert_eq!((page.width_mm, page.height_mm), A4_MM);
        let ipp = printer(PrinterKind::Network, Some(NetworkProtocol::Ipp), None);
        let roll = vec![paper("roll", 58.0, 0.0)];
        let page = CalibrationPage::for_printer(&ipp, &capabilities(roll, Some("roll"))).unwrap();
        assert_eq!((page.width_mm, page.height_mm), (58.0, ROLL_PAGE_HEIGHT_MM));
    }

    /// Black dots of `bitmap` at (`x`, `y`).
    fn black(bitmap: &crate::raster::Bitmap, x: u32, y: u32) -> bool {
        bitmap.bits[y as usize * bitmap.stride + x as usize / 8] & (0x80 >> (x % 8)) != 0
    }

    #[test]
    fn pdf_renders_rulers_crosshairs_and_rectangle_where_documented() {
        // 100 x 60 mm at 254 dpi: 10 dots per millimetre.
        let page = CalibrationPage {
            width_mm: 100.0,
            height_mm: 60.0,
            dpi: 254,
        };
        let pdf = page.pdf().unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/BaseFont/Helvetica"), "{text}");
        assert!(
            text.contains("(oneosx calibration 100x60 mm dpi 254) Tj"),
            "{text}"
        );

        let profile = PrinterProfile {
            dpi: 254,
            media: Some(Media {
                width_mm: 100.0,
                height_mm: Some(60.0),
                gap_mm: 2.0,
            }),
            ..PrinterProfile::default()
        };
        let render = MediaRender {
            orientation: None,
            scale: Scale::Actual,
            pages: None,
            halftone: Halftone::Threshold,
            calibrate: false,
        };
        let mut pages = Vec::new();
        media_bitmaps(&PrintDocument::Pdf(pdf), &profile, &render, &mut |bitmap| {
            pages.push(bitmap);
            Ok(())
        })
        .unwrap();
        let [bitmap] = pages.as_slice() else {
            panic!("one page expected");
        };
        assert_eq!((bitmap.width, bitmap.height), (1000, 600));
        // Ruler ticks: 1 mm ticks reach 1.5 mm, 5 mm ticks 2.5 mm and
        // 10 mm ticks 4 mm, on both edges.
        assert!(black(bitmap, 10, 10) && !black(bitmap, 17, 10));
        assert!(black(bitmap, 100, 35) && !black(bitmap, 100, 43));
        assert!(black(bitmap, 50, 10) && !black(bitmap, 50, 27));
        assert!(black(bitmap, 10, 50) && !black(bitmap, 27, 50));
        assert!(black(bitmap, 35, 100) && !black(bitmap, 43, 100));
        assert!(!black(bitmap, 50, 50));
        // Crosshair centres 10 mm from each corner.
        for (x, y) in [(100, 100), (900, 100), (100, 500), (900, 500)] {
            assert!(black(bitmap, x, y), "{x},{y}");
            assert!(
                black(bitmap, x + 25, y) && black(bitmap, x, y - 25),
                "{x},{y}"
            );
            assert!(!black(bitmap, x + 35, y + 5), "{x},{y}");
        }
        // The rectangle spans 25..75 x 15..45 mm; its 0.25 mm border is
        // 2 or 3 dots wide.
        let near = |x: u32, y: u32| (x - 2..=x + 2).any(|x| black(bitmap, x, y));
        assert!(near(250, 300) && near(750, 300), "sides");
        let near = |x: u32, y: u32| (y - 2..=y + 2).any(|y| black(bitmap, x, y));
        assert!(near(500, 150) && near(500, 450), "top and bottom");
        for (x, y) in [(240, 300), (260, 300), (740, 300), (760, 300), (500, 140)] {
            assert!(!black(bitmap, x, y), "{x},{y}");
        }
        // The label is centred in the rectangle.
        assert!((330..670).any(|x| black(bitmap, x, 300)));
    }

    #[tokio::test]
    async fn print_calibration_page_queues_a_pdf_on_the_default_paper() {
        use crate::ids;
        use crate::job::{ContentType, JobState};
        use crate::model::PrinterState;
        use crate::testing::{FakeSystem, TestAgent, eventually};

        const A: &str = "Printer A";
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let id = ids::system_printer_id(A);
        let record = t.agent.print_calibration_page(&id).unwrap();
        assert_eq!(record.content_type, ContentType::Pdf);
        assert_eq!(record.document_name, "Calibration page");
        assert_eq!(record.printer, id);
        let inner = t.agent.inner();
        eventually("the calibration page to print", || {
            inner
                .job(&record.id)
                .is_some_and(|r| r.state == JobState::Printed)
        })
        .await;
        let documents = t.fake.documents();
        let PrintDocument::Pdf(bytes) = &documents[0].2 else {
            panic!("expected a PDF");
        };
        // What the job carries is the generated PDF (post-processing may
        // re-save it).
        assert!(bytes.starts_with(b"%PDF-"));
        let text = String::from_utf8_lossy(bytes);
        assert!(text.contains("/Helvetica"), "{text}");
        assert!(bytes.windows(5).any(|w| w == b"%%EOF"));

        let err = t.agent.print_calibration_page("missing").unwrap_err();
        assert_eq!(err.code, ErrorCode::PrinterNotFound);
    }

    #[test]
    fn millimetres_drop_trailing_zero() {
        assert_eq!(Millimetres(60.0).to_string(), "60");
        assert_eq!(Millimetres(76.2).to_string(), "76.2");
        assert_eq!(Millimetres(f64::from(76.2f32)).to_string(), "76.2");
    }
}

//! Printer attributes from `Get-Printer-Attributes` and their mapping to the
//! agent's model (capabilities, status, paper sizes).

use super::codec::{self, Attribute, Message, Value, group};
use super::{JPEG, PDF, PNG, PWG_RASTER};
use crate::model::{Capabilities, Paper, PrinterState, PrinterStatus, StatusDetail, Tray};

/// Attributes requested from the printer.
pub(super) const REQUESTED: &[&str] = &[
    "printer-name",
    "printer-make-and-model",
    "printer-state",
    "printer-state-reasons",
    "document-format-supported",
    "media-supported",
    "media-default",
    "media-col-database",
    "media-size-supported",
    "media-source-supported",
    "sides-supported",
    "print-color-mode-supported",
    "print-color-mode-default",
    "color-supported",
    "printer-resolution-supported",
    "printer-resolution-default",
    "copies-supported",
    "multiple-document-handling-supported",
    "orientation-requested-supported",
    "print-scaling-supported",
    "page-ranges-supported",
    "pwg-raster-document-resolution-supported",
    "pwg-raster-document-type-supported",
    "pwg-raster-document-sheet-back",
];

/// A width x height in hundredths of millimetres (IPP's unit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Size {
    pub x: i32,
    pub y: i32,
}

impl Size {
    pub(super) fn from_mm(width_mm: f32, height_mm: f32) -> Self {
        Size {
            x: (width_mm * 100.0).round() as i32,
            y: (height_mm * 100.0).round() as i32,
        }
    }

    pub(crate) fn width_mm(self) -> f32 {
        self.x as f32 / 100.0
    }

    pub(crate) fn height_mm(self) -> f32 {
        self.y as f32 / 100.0
    }
}

/// The printer attributes the agent uses.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct PrinterAttributes {
    pub name: Option<String>,
    pub model: Option<String>,
    pub state: Option<i32>,
    pub reasons: Vec<String>,
    pub formats: Vec<String>,
    pub media: Vec<String>,
    pub media_default: Option<String>,
    /// Sizes from `media-col-database`, keyed by `media-key` or
    /// `media-size-name` when present.
    pub media_db: Vec<(Option<String>, Size)>,
    /// A size range is listed (`media-size-supported` or
    /// `media-col-database`), or `custom_min_`/`custom_max_` media.
    pub custom_sizes: bool,
    pub sources: Vec<String>,
    pub sides: Vec<String>,
    pub color_modes: Vec<String>,
    pub color_mode_default: Option<String>,
    pub color_supported: bool,
    /// Dots per inch.
    pub resolution_default: Option<(u32, u32)>,
    pub resolutions: Vec<(u32, u32)>,
    pub copies: Option<(i32, i32)>,
    pub document_handling: Vec<String>,
    pub orientations: Vec<i32>,
    pub scalings: Vec<String>,
    pub page_ranges: bool,
    pub raster_resolutions: Vec<(u32, u32)>,
    pub raster_types: Vec<String>,
    pub sheet_back: Option<String>,
}

fn strings(attribute: Option<&Attribute>) -> Vec<String> {
    attribute
        .map(|a| {
            a.values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn first_string(attribute: Option<&Attribute>) -> Option<String> {
    attribute
        .and_then(|a| a.values.first())
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
}

fn dpi(value: &Value) -> Option<(u32, u32)> {
    let Value::Resolution { x, y, units } = value else {
        return None;
    };
    let convert = |v: i32| -> Option<u32> {
        let v = u32::try_from(v).ok().filter(|v| *v > 0)?;
        match *units {
            codec::DOTS_PER_INCH => Some(v),
            codec::DOTS_PER_CM => Some((f64::from(v) * 2.54).round() as u32),
            _ => None,
        }
    };
    Some((convert(*x)?, convert(*y)?))
}

fn member<'a>(members: &'a [Attribute], name: &str) -> Option<&'a Value> {
    members
        .iter()
        .find(|m| m.name == name)
        .and_then(|m| m.values.first())
}

impl PrinterAttributes {
    pub(super) fn from_message(message: &Message) -> Self {
        Self::from_lookup(|name| message.attribute(group::PRINTER, name))
    }

    /// One printer group of a `CUPS-Get-Printers` response.
    #[cfg(unix)]
    pub(super) fn from_group(attributes: &[Attribute]) -> Self {
        Self::from_lookup(|name| attributes.iter().find(|a| a.name == name))
    }

    fn from_lookup<'a>(get: impl Fn(&str) -> Option<&'a Attribute>) -> Self {
        let mut attributes = PrinterAttributes {
            name: first_string(get("printer-name")),
            model: first_string(get("printer-make-and-model")),
            state: get("printer-state")
                .and_then(|a| a.values.first())
                .and_then(Value::as_int),
            reasons: strings(get("printer-state-reasons")),
            formats: strings(get("document-format-supported")),
            media: Vec::new(),
            media_default: first_string(get("media-default")),
            sources: strings(get("media-source-supported")),
            sides: strings(get("sides-supported")),
            color_modes: strings(get("print-color-mode-supported")),
            color_mode_default: first_string(get("print-color-mode-default")),
            color_supported: get("color-supported")
                .and_then(|a| a.values.first())
                .is_some_and(|v| *v == Value::Boolean(true)),
            resolution_default: get("printer-resolution-default")
                .and_then(|a| a.values.first())
                .and_then(dpi),
            resolutions: get("printer-resolution-supported")
                .map(|a| a.values.iter().filter_map(dpi).collect())
                .unwrap_or_default(),
            copies: get("copies-supported")
                .and_then(|a| a.values.first())
                .and_then(|v| match v {
                    Value::Range { lower, upper } => Some((*lower, *upper)),
                    Value::Integer(n) => Some((1, *n)),
                    _ => None,
                }),
            document_handling: strings(get("multiple-document-handling-supported")),
            orientations: get("orientation-requested-supported")
                .map(|a| a.values.iter().filter_map(Value::as_int).collect())
                .unwrap_or_default(),
            scalings: strings(get("print-scaling-supported")),
            page_ranges: get("page-ranges-supported")
                .and_then(|a| a.values.first())
                .is_some_and(|v| *v == Value::Boolean(true)),
            raster_resolutions: get("pwg-raster-document-resolution-supported")
                .map(|a| a.values.iter().filter_map(dpi).collect())
                .unwrap_or_default(),
            raster_types: strings(get("pwg-raster-document-type-supported")),
            sheet_back: first_string(get("pwg-raster-document-sheet-back")),
            ..PrinterAttributes::default()
        };
        for keyword in strings(get("media-supported")) {
            if keyword.starts_with("custom_min_") || keyword.starts_with("custom_max_") {
                attributes.custom_sizes = true;
            } else if !attributes.media.contains(&keyword) {
                attributes.media.push(keyword);
            }
        }
        if let Some(sizes) = get("media-size-supported") {
            for value in &sizes.values {
                if let Value::Collection(members) = value
                    && members.iter().any(|m| {
                        m.values
                            .first()
                            .is_some_and(|v| matches!(v, Value::Range { .. }))
                    })
                {
                    attributes.custom_sizes = true;
                }
            }
        }
        if let Some(database) = get("media-col-database") {
            for value in &database.values {
                let Value::Collection(entry) = value else {
                    continue;
                };
                let Some(Value::Collection(size)) = member(entry, "media-size") else {
                    continue;
                };
                match (member(size, "x-dimension"), member(size, "y-dimension")) {
                    (Some(Value::Integer(x)), Some(Value::Integer(y))) if *x > 0 && *y > 0 => {
                        let key = member(entry, "media-key")
                            .or_else(|| member(entry, "media-size-name"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        attributes.media_db.push((key, Size { x: *x, y: *y }));
                    }
                    (Some(Value::Range { .. }), _) | (_, Some(Value::Range { .. })) => {
                        attributes.custom_sizes = true;
                    }
                    _ => {}
                }
            }
        }
        attributes
    }

    pub(super) fn supports_format(&self, mime: &str) -> bool {
        self.formats.iter().any(|f| f.eq_ignore_ascii_case(mime))
    }

    /// Size of a media keyword: self-describing name, then
    /// `media-col-database`, then the IPP/1.1 legacy names.
    pub(super) fn media_size(&self, keyword: &str) -> Option<Size> {
        parse_media_name(keyword)
            .map(|m| m.size)
            .or_else(|| {
                self.media_db
                    .iter()
                    .find(|(key, _)| key.as_deref() == Some(keyword))
                    .map(|(_, size)| *size)
            })
            .or_else(|| legacy_media(keyword).map(|(_, size)| size))
    }

    pub(super) fn capabilities(&self) -> Capabilities {
        let papers: Vec<Paper> = self
            .media
            .iter()
            .filter_map(|keyword| {
                let size = self.media_size(keyword)?;
                Some(Paper {
                    id: keyword.clone(),
                    name: media_display_name(keyword, size),
                    width_mm: size.width_mm(),
                    height_mm: size.height_mm(),
                })
            })
            .collect();
        let default_paper = self
            .media_default
            .as_ref()
            .filter(|d| papers.iter().any(|p| &p.id == *d))
            .cloned();
        Capabilities {
            documents: [PDF, JPEG, PNG, PWG_RASTER]
                .iter()
                .any(|format| self.supports_format(format)),
            papers,
            default_paper,
            custom_paper: self.custom_sizes,
            trays: self
                .sources
                .iter()
                .map(|id| Tray {
                    id: id.clone(),
                    name: keyword_display_name(id),
                })
                .collect(),
            duplex: self
                .sides
                .iter()
                .any(|s| s == "two-sided-long-edge" || s == "two-sided-short-edge"),
            color: self.supports_color(),
            dpi: self
                .resolution_default
                .or_else(|| self.resolutions.first().copied())
                .and_then(|(x, _)| u16::try_from(x).ok()),
        }
    }

    pub(super) fn supports_color(&self) -> bool {
        if self.color_modes.is_empty() {
            self.color_supported
        } else {
            self.color_modes.iter().any(|m| m == "color")
        }
    }

    pub(super) fn status(&self) -> PrinterStatus {
        let mut details = Vec::new();
        let mut paused = false;
        for reason in &self.reasons {
            if reason.ends_with("-report") {
                continue;
            }
            let base = reason
                .strip_suffix("-error")
                .or_else(|| reason.strip_suffix("-warning"))
                .unwrap_or(reason);
            let detail = match base {
                "media-empty" | "media-needed" => Some(StatusDetail::PaperOut),
                "media-jam" => Some(StatusDetail::PaperJam),
                "door-open" | "cover-open" | "interlock-open" => Some(StatusDetail::DoorOpen),
                "offline" | "shutdown" => Some(StatusDetail::WorkOffline),
                "toner-empty"
                | "marker-supply-empty"
                | "input-tray-missing"
                | "output-area-full"
                | "output-tray-missing" => Some(StatusDetail::UserIntervention),
                "paused" | "moving-to-paused" => {
                    paused = true;
                    None
                }
                _ => None,
            };
            if let Some(detail) = detail
                && !details.contains(&detail)
            {
                details.push(detail);
            }
        }
        let mut state = match self.state {
            Some(3) => PrinterState::Ready,
            Some(4) => PrinterState::Busy,
            Some(5) if paused && details.is_empty() => PrinterState::Paused,
            Some(5) => PrinterState::Error,
            _ => PrinterState::Unknown,
        };
        if details.contains(&StatusDetail::WorkOffline) {
            state = PrinterState::Offline;
        }
        PrinterStatus {
            state,
            details,
            spooler_jobs: None,
        }
    }
}

/// A parsed PWG 5101.1 self-describing media name, e.g.
/// `iso_a4_210x297mm` or `na_letter_8.5x11in`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MediaName<'a> {
    pub class: &'a str,
    pub size_name: &'a str,
    pub width: &'a str,
    pub height: &'a str,
    pub unit: &'a str,
    pub size: Size,
}

pub(crate) fn parse_media_name(keyword: &str) -> Option<MediaName<'_>> {
    let (class, rest) = keyword.split_once('_')?;
    let (size_name, dims) = rest.rsplit_once('_')?;
    let (dims, unit, hundredths_per_unit) = match (dims.strip_suffix("mm"), dims.strip_suffix("in"))
    {
        (Some(d), _) => (d, "mm", 100.0),
        (None, Some(d)) => (d, "in", 2540.0),
        (None, None) => return None,
    };
    let (width, height) = dims.split_once('x')?;
    let parse = |s: &str| -> Option<i32> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return None;
        }
        let v: f64 = s.parse().ok()?;
        let hundredths = (v * hundredths_per_unit).round();
        (hundredths > 0.0 && hundredths < 10_000_000.0).then_some(hundredths as i32)
    };
    Some(MediaName {
        class,
        size_name,
        width,
        height,
        unit,
        size: Size {
            x: parse(width)?,
            y: parse(height)?,
        },
    })
}

/// A friendly paper name: well-known sizes by name (A4, Letter), others by
/// their dimensions (`4 x 6 in`, `100 x 150 mm`).
pub(super) fn media_display_name(keyword: &str, size: Size) -> String {
    if let Some(media) = parse_media_name(keyword) {
        if let Some(name) = well_known_name(media.class, media.size_name) {
            return name;
        }
        return format!("{} x {} {}", media.width, media.height, media.unit);
    }
    if let Some((name, _)) = legacy_media(keyword) {
        return name.to_owned();
    }
    let mm = |v: i32| {
        let mm = f64::from(v) / 100.0;
        if mm.fract().abs() < 0.05 {
            format!("{mm:.0}")
        } else {
            format!("{mm:.1}")
        }
    };
    format!("{} x {} mm", mm(size.x), mm(size.y))
}

fn well_known_name(class: &str, size_name: &str) -> Option<String> {
    let series = |prefix: &str, label: &str| -> Option<String> {
        let n = size_name.strip_prefix(prefix)?;
        (!n.is_empty() && n.len() <= 2 && n.bytes().all(|b| b.is_ascii_digit()))
            .then(|| format!("{label}{n}"))
    };
    match class {
        "iso" => series("a", "A")
            .or_else(|| series("b", "B"))
            .or_else(|| series("c", "C"))
            .or_else(|| (size_name == "dl").then(|| "DL".to_owned())),
        "jis" => series("b", "JIS B"),
        "na" => match size_name {
            "letter" => Some("Letter"),
            "legal" => Some("Legal"),
            "executive" => Some("Executive"),
            "ledger" => Some("Ledger"),
            "invoice" => Some("Statement"),
            "number-10" => Some("Envelope #10"),
            "monarch" => Some("Monarch"),
            "foolscap" => Some("Foolscap"),
            _ => None,
        }
        .map(str::to_owned),
        "jpn" if size_name == "hagaki" => Some("Hagaki".to_owned()),
        "prc" | "roc" => match size_name {
            "16k" => Some("16K".to_owned()),
            "8k" => Some("8K".to_owned()),
            _ => None,
        },
        _ => None,
    }
}

/// IPP/1.1 media names without dimensions still used by older printers.
fn legacy_media(keyword: &str) -> Option<(&'static str, Size)> {
    let (name, x, y) = match keyword {
        "iso-a3" | "iso-a3-white" => ("A3", 29700, 42000),
        "iso-a4" | "iso-a4-white" | "a4" => ("A4", 21000, 29700),
        "iso-a5" | "iso-a5-white" | "a5" => ("A5", 14800, 21000),
        "iso-a6" | "iso-a6-white" => ("A6", 10500, 14800),
        "iso-b4" | "iso-b4-white" => ("B4", 25000, 35300),
        "iso-b5" | "iso-b5-white" => ("B5", 17600, 25000),
        "jis-b4" | "jis-b4-white" => ("JIS B4", 25700, 36400),
        "jis-b5" | "jis-b5-white" => ("JIS B5", 18200, 25700),
        "na-letter" | "na-letter-white" | "letter" => ("Letter", 21590, 27940),
        "na-legal" | "na-legal-white" | "legal" => ("Legal", 21590, 35560),
        "executive" | "executive-white" => ("Executive", 18415, 26670),
        "ledger" | "tabloid" => ("Ledger", 27940, 43180),
        "iso-designated-long" => ("DL", 11000, 22000),
        "iso-c5" => ("C5", 16200, 22900),
        "na-number-10-envelope" => ("Envelope #10", 10477, 24130),
        "monarch-envelope" => ("Monarch", 9843, 19050),
        _ => return None,
    };
    Some((name, Size { x, y }))
}

/// `tray-1` → `Tray 1`, `manual` → `Manual`.
pub(super) fn keyword_display_name(keyword: &str) -> String {
    let spaced = keyword.replace(['-', '_'], " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::ipp::codec::Group;

    fn kw(s: &str) -> Value {
        Value::Keyword(s.to_owned())
    }

    fn media_col(x: Value, y: Value) -> Value {
        Value::Collection(vec![Attribute::new(
            "media-size",
            Value::Collection(vec![
                Attribute::new("x-dimension", x),
                Attribute::new("y-dimension", y),
            ]),
        )])
    }

    pub(in crate::ipp) fn office_printer() -> Message {
        Message {
            version: (2, 0),
            code: 0,
            request_id: 1,
            groups: vec![Group {
                tag: group::PRINTER,
                attributes: vec![
                    Attribute::new("printer-name", Value::Name("Office".into())),
                    Attribute::new(
                        "printer-make-and-model",
                        Value::Text("HP LaserJet M404".into()),
                    ),
                    Attribute::new("printer-state", Value::Enum(3)),
                    Attribute::new("printer-state-reasons", kw("none")),
                    Attribute::with_values(
                        "document-format-supported",
                        vec![
                            Value::MimeType("application/pdf".into()),
                            Value::MimeType("image/pwg-raster".into()),
                        ],
                    ),
                    Attribute::with_values(
                        "media-supported",
                        vec![
                            kw("iso_a4_210x297mm"),
                            kw("na_letter_8.5x11in"),
                            kw("oe_4x6-label_4x6in"),
                            kw("iso_a4_210x297mm"),
                            kw("iso-a5"),
                            kw("custom_min_76.2x127mm"),
                            kw("custom_max_215.9x355.6mm"),
                            kw("om_mystery"),
                        ],
                    ),
                    Attribute::new("media-default", kw("iso_a4_210x297mm")),
                    Attribute::with_values(
                        "media-col-database",
                        vec![
                            media_col(Value::Integer(21000), Value::Integer(29700)),
                            Value::Collection(vec![
                                Attribute::new("media-key", kw("om_mystery")),
                                Attribute::new(
                                    "media-size",
                                    Value::Collection(vec![
                                        Attribute::new("x-dimension", Value::Integer(9000)),
                                        Attribute::new("y-dimension", Value::Integer(12050)),
                                    ]),
                                ),
                            ]),
                        ],
                    ),
                    Attribute::with_values(
                        "media-source-supported",
                        vec![kw("auto"), kw("tray-1"), kw("manual")],
                    ),
                    Attribute::with_values(
                        "sides-supported",
                        vec![kw("one-sided"), kw("two-sided-long-edge")],
                    ),
                    Attribute::with_values(
                        "print-color-mode-supported",
                        vec![kw("auto"), kw("monochrome")],
                    ),
                    Attribute::new(
                        "printer-resolution-default",
                        Value::Resolution {
                            x: 600,
                            y: 600,
                            units: codec::DOTS_PER_INCH,
                        },
                    ),
                ],
            }],
        }
    }

    #[test]
    fn maps_capabilities() {
        let printer = PrinterAttributes::from_message(&office_printer());
        let caps = printer.capabilities();
        let summary: Vec<(&str, &str, f32, f32)> = caps
            .papers
            .iter()
            .map(|p| (p.id.as_str(), p.name.as_str(), p.width_mm, p.height_mm))
            .collect();
        assert_eq!(
            summary,
            [
                ("iso_a4_210x297mm", "A4", 210.0, 297.0),
                ("na_letter_8.5x11in", "Letter", 215.9, 279.4),
                ("oe_4x6-label_4x6in", "4 x 6 in", 101.6, 152.4),
                ("iso-a5", "A5", 148.0, 210.0),
                ("om_mystery", "90 x 120.5 mm", 90.0, 120.5),
            ]
        );
        assert!(caps.documents);
        assert_eq!(caps.default_paper.as_deref(), Some("iso_a4_210x297mm"));
        assert!(caps.custom_paper);
        assert_eq!(
            caps.trays
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            ["Auto", "Tray 1", "Manual"]
        );
        assert!(caps.duplex);
        assert!(!caps.color);
        assert_eq!(caps.dpi, Some(600));
    }

    #[test]
    fn custom_paper_from_size_ranges() {
        let mut message = office_printer();
        message.groups[0]
            .attributes
            .retain(|a| a.name != "media-supported");
        assert!(!PrinterAttributes::from_message(&message).custom_sizes);
        let range = |lower, upper| Value::Range { lower, upper };

        let mut supported = message.clone();
        supported.groups[0].attributes.push(Attribute::new(
            "media-size-supported",
            Value::Collection(vec![
                Attribute::new("x-dimension", range(7620, 21590)),
                Attribute::new("y-dimension", range(12700, 35560)),
            ]),
        ));
        assert!(PrinterAttributes::from_message(&supported).custom_sizes);

        message.groups[0]
            .attributes
            .retain(|a| a.name != "media-col-database");
        message.groups[0].attributes.push(Attribute::new(
            "media-col-database",
            media_col(range(7620, 21590), range(12700, 35560)),
        ));
        assert!(PrinterAttributes::from_message(&message).custom_sizes);
    }

    #[test]
    fn parses_self_describing_names() {
        let a4 = parse_media_name("iso_a4_210x297mm").unwrap();
        assert_eq!((a4.class, a4.size_name), ("iso", "a4"));
        assert_eq!(a4.size, Size { x: 21000, y: 29700 });
        let label = parse_media_name("oe_4x6-label_4x6in").unwrap();
        assert_eq!(label.size, Size { x: 10160, y: 15240 });
        assert_eq!(
            parse_media_name("na_index-3x5_3x5in").unwrap().size_name,
            "index-3x5"
        );
        assert_eq!(parse_media_name("iso_a4"), None);
        assert_eq!(parse_media_name("iso_a4_x297mm"), None);
        assert_eq!(parse_media_name("iso_a4_-210x297mm"), None);
        assert_eq!(parse_media_name("iso_a4_0x297mm"), None);
        assert_eq!(parse_media_name("iso_a4_210x297cm"), None);
        assert_eq!(
            media_display_name("jis_b5_182x257mm", Size { x: 18200, y: 25700 }),
            "JIS B5"
        );
        assert_eq!(
            media_display_name("om_100x150_100x150mm", Size { x: 10000, y: 15000 }),
            "100 x 150 mm"
        );
    }

    #[test]
    fn maps_printer_status() {
        let status = |state: i32, reasons: &[&str]| {
            PrinterAttributes {
                state: Some(state),
                reasons: reasons.iter().map(|s| (*s).to_owned()).collect(),
                ..PrinterAttributes::default()
            }
            .status()
        };
        assert_eq!(status(3, &["none"]).state, PrinterState::Ready);
        assert_eq!(status(4, &[]).state, PrinterState::Busy);
        assert_eq!(status(5, &["paused"]).state, PrinterState::Paused);
        let jam = status(5, &["media-jam-error", "paused"]);
        assert_eq!(jam.state, PrinterState::Error);
        assert_eq!(jam.details, [StatusDetail::PaperJam]);
        let empty = status(
            3,
            &[
                "media-empty-warning",
                "media-needed-error",
                "cover-open-report",
            ],
        );
        assert_eq!(empty.details, [StatusDetail::PaperOut]);
        let offline = status(5, &["offline-error"]);
        assert_eq!(offline.state, PrinterState::Offline);
        assert_eq!(offline.details, [StatusDetail::WorkOffline]);
        assert_eq!(status(9, &[]).state, PrinterState::Unknown);
    }

    #[test]
    fn converts_dpcm_resolutions() {
        let value = Value::Resolution {
            x: 118,
            y: 118,
            units: codec::DOTS_PER_CM,
        };
        assert_eq!(dpi(&value), Some((300, 300)));
        let bad = Value::Resolution {
            x: -1,
            y: 300,
            units: codec::DOTS_PER_INCH,
        };
        assert_eq!(dpi(&bad), None);
    }
}

//! The IPP server of shared printers, exercised with the agent's own IPP
//! client and raw requests against an in-process agent with a fake system
//! printer.

use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::raster::tests::{pdf_images, pwg_header, urf_header};
use super::raster::{PWG_SYNC, Pixels, URF_MAGIC};
use crate::agent::SettingsUpdate;
use crate::error::ErrorCode;
use crate::ipp::codec::{Attribute, Group, Message, Value, group};
use crate::ipp::{self, IppTarget};
use crate::job::{JobState, Source};
use crate::model::{PrinterState, Scale, SpoolerJobStatus};
use crate::system::{Document, DocumentSettings, PaperChoice, SpoolerJob};
use crate::testing::{FakeSystem, TestAgent, eventually};

struct Shared {
    t: TestAgent,
    id: String,
    port: u16,
}

impl Shared {
    /// An agent with LAN access on and its system printer "Office" (A4,
    /// Letter, color, duplex, 300 dpi) shared.
    async fn start() -> Self {
        let shared = Self::unshared().await;
        shared.t.agent.set_printer_shared(&shared.id, true).unwrap();
        shared
    }

    async fn unshared() -> Self {
        let t = TestAgent::start(FakeSystem::new(&[("Office", PrinterState::Ready)])).await;
        t.agent
            .update_settings(SettingsUpdate {
                lan_enabled: Some(true),
                ..SettingsUpdate::default()
            })
            .await
            .unwrap();
        let crate::ServiceStatus::Running {
            port, lan: true, ..
        } = t.agent.service()
        else {
            panic!("LAN access is not running");
        };
        let id = t.agent.printers()[0].id.clone();
        Self { t, id, port }
    }

    fn target(&self) -> IppTarget {
        IppTarget {
            host: "127.0.0.1".to_owned(),
            port: self.port,
            path: format!("/ipp/print/{}", self.id),
            tls: false,
            pin: None,
            socket: None,
            user: None,
        }
    }

    /// Runs a blocking IPP client call off the runtime.
    async fn client<T: Send + 'static>(
        &self,
        call: impl FnOnce(IppTarget) -> T + Send + 'static,
    ) -> T {
        let target = self.target();
        tokio::task::spawn_blocking(move || call(target))
            .await
            .unwrap()
    }

    /// Sends a raw IPP request; returns the HTTP status and body.
    async fn post(&self, host: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", self.port))
            .await
            .unwrap();
        let head = format!(
            "POST /ipp/print/{} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.id,
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(body).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let status = std::str::from_utf8(&response[9..12])
            .unwrap()
            .parse()
            .unwrap();
        (status, response[split + 4..].to_vec())
    }

    /// Sends an IPP operation with `operation` and `job` attributes and
    /// `data`; returns the decoded answer.
    async fn ipp(
        &self,
        code: u16,
        operation: Vec<Attribute>,
        job: Vec<Attribute>,
        data: &[u8],
    ) -> Message {
        let mut attributes = vec![
            Attribute::new("attributes-charset", Value::Charset("utf-8".into())),
            Attribute::new(
                "attributes-natural-language",
                Value::NaturalLanguage("en".into()),
            ),
            Attribute::new(
                "printer-uri",
                Value::Uri(format!(
                    "ipp://127.0.0.1:{}/ipp/print/{}",
                    self.port, self.id
                )),
            ),
            Attribute::new("requesting-user-name", Value::Name("tester".into())),
        ];
        attributes.extend(operation);
        let mut groups = vec![Group {
            tag: group::OPERATION,
            attributes,
        }];
        if !job.is_empty() {
            groups.push(Group {
                tag: group::JOB,
                attributes: job,
            });
        }
        let mut body = Message {
            version: (2, 0),
            code,
            request_id: 7,
            groups,
        }
        .encode()
        .unwrap();
        body.extend_from_slice(data);
        let (status, answer) = self.post(&format!("127.0.0.1:{}", self.port), &body).await;
        assert_eq!(status, 200);
        let (message, _) = Message::decode(&answer).unwrap();
        assert_eq!(message.request_id, 7);
        message
    }
}

const PRINT_JOB: u16 = 0x0002;
const CREATE_JOB: u16 = 0x0005;
const SEND_DOCUMENT: u16 = 0x0006;
const CANCEL_JOB: u16 = 0x0008;
const GET_JOB_ATTRIBUTES: u16 = 0x0009;
const GET_PRINTER_ATTRIBUTES: u16 = 0x000B;

fn mime(value: &str) -> Attribute {
    Attribute::new("document-format", Value::MimeType(value.to_owned()))
}

fn job_id(message: &Message) -> i32 {
    message
        .attribute(group::JOB, "job-id")
        .and_then(|a| a.values.first())
        .and_then(Value::as_int)
        .unwrap()
}

fn job_state(message: &Message) -> (i32, Vec<String>) {
    let get = |name| message.attribute(group::JOB, name).unwrap();
    (
        get("job-state").values[0].as_int().unwrap(),
        get("job-state-reasons")
            .values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}

/// A white page of `width` x `height` pixels: every line is a fill.
fn white_lines(height: u32) -> Vec<u8> {
    let mut data = Vec::new();
    let mut left = height;
    while left > 0 {
        let lines = left.min(256);
        data.extend([(lines - 1) as u8, 0x80]);
        left -= lines;
    }
    data
}

fn a4_settings() -> DocumentSettings {
    DocumentSettings {
        paper: PaperChoice::Id("iso_a4_210x297mm".to_owned()),
        orientation: None,
        duplex: None,
        color: None,
        scale: Scale::Actual,
        pages: None,
        tray: None,
        copies: 1,
    }
}

#[tokio::test]
async fn printer_attributes_describe_an_ipp_everywhere_printer() {
    let s = Shared::start().await;
    let info = s.client(|target| ipp::probe(&target)).await.unwrap();
    assert_eq!(info.name.as_deref(), Some("Office"));
    for format in [
        "application/pdf",
        "image/jpeg",
        "image/urf",
        "image/pwg-raster",
    ] {
        assert!(info.formats.iter().any(|f| f == format), "{format}");
    }
    let papers: Vec<&str> = info
        .capabilities
        .papers
        .iter()
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(papers, ["iso_a4_210x297mm", "na_letter_8.5x11in"]);
    assert_eq!(
        info.capabilities.default_paper.as_deref(),
        Some("iso_a4_210x297mm")
    );
    assert!(info.capabilities.duplex && info.capabilities.color);
    assert_eq!(info.capabilities.dpi, Some(300));
    assert_eq!(info.status.state, PrinterState::Ready);

    let answer = s
        .ipp(GET_PRINTER_ATTRIBUTES, Vec::new(), Vec::new(), &[])
        .await;
    assert_eq!(answer.code, 0);
    for name in [
        "printer-uri-supported",
        "uri-authentication-supported",
        "uri-security-supported",
        "printer-name",
        "printer-state",
        "printer-state-reasons",
        "printer-is-accepting-jobs",
        "printer-up-time",
        "printer-uuid",
        "printer-more-info",
        "printer-make-and-model",
        "operations-supported",
        "ipp-versions-supported",
        "charset-configured",
        "natural-language-configured",
        "document-format-supported",
        "document-format-default",
        "copies-supported",
        "sides-supported",
        "print-color-mode-supported",
        "media-supported",
        "media-default",
        "media-col-database",
        "media-col-default",
        "media-size-supported",
        "printer-resolution-supported",
        "pwg-raster-document-resolution-supported",
        "pwg-raster-document-type-supported",
        "pwg-raster-document-sheet-back",
        "urf-supported",
        "finishings-default",
        "finishings-supported",
        "output-bin-default",
        "output-bin-supported",
        "pages-per-minute",
        "pages-per-minute-color",
        "identify-actions-default",
        "identify-actions-supported",
        "preferred-attributes-supported",
        "multiple-operation-time-out-action",
        "overrides-supported",
        "print-content-optimize-default",
        "print-rendering-intent-default",
        "printer-config-change-date-time",
        "printer-config-change-time",
        "printer-geo-location",
        "printer-icons",
        "printer-organization",
        "printer-organizational-unit",
        "printer-state-change-date-time",
        "printer-state-change-time",
        "printer-supply",
        "printer-supply-description",
        "printer-supply-info-uri",
    ] {
        assert!(
            answer.attribute(group::PRINTER, name).is_some(),
            "{name} is missing"
        );
    }
    let first = |name| {
        answer
            .attribute(group::PRINTER, name)
            .unwrap()
            .values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        first("printer-uri-supported"),
        [format!("ipp://127.0.0.1:{}/ipp/print/{}", s.port, s.id)]
    );
    assert_eq!(
        first("urf-supported"),
        ["V1.4", "CP1", "PQ4", "RS300", "W8", "SRGB24", "DM1"]
    );
    assert_eq!(
        first("pwg-raster-document-type-supported"),
        ["black_1", "sgray_8", "srgb_8"]
    );
    assert!(first("printer-uuid")[0].starts_with("urn:uuid:"));

    // Only the requested attributes.
    let answer = s
        .ipp(
            GET_PRINTER_ATTRIBUTES,
            vec![Attribute::with_values(
                "requested-attributes",
                vec![Value::Keyword("printer-state".into())],
            )],
            Vec::new(),
            &[],
        )
        .await;
    let names: Vec<&str> = answer.groups[1]
        .attributes
        .iter()
        .map(|a| a.name.as_str())
        .collect();
    assert_eq!(names, ["printer-state"]);
}

#[tokio::test]
async fn shared_printers_are_advertised_while_lan_access_runs() {
    let s = Shared::start().await;
    let inner = s.t.agent.inner();
    let adverts = inner.shared_adverts();
    let advert = &adverts[&s.id];
    assert_eq!(advert.instance, "Office (oneosx)");
    assert_eq!(advert.port, s.port);
    assert!(advert.host.starts_with("oneosx-") && advert.host.ends_with(".local."));
    let txt = |key: &str| {
        advert
            .txt
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
            .unwrap()
    };
    assert_eq!(txt("rp"), format!("ipp/print/{}", s.id));
    assert_eq!(txt("URF"), "V1.4,CP1,PQ4,RS300,W8,SRGB24,DM1");
    assert_eq!(txt("Color"), "T");
    assert!(txt("pdl").contains("image/urf"));

    s.t.agent
        .update_settings(SettingsUpdate {
            lan_enabled: Some(false),
            ..SettingsUpdate::default()
        })
        .await
        .unwrap();
    eventually("the advertisement to be withdrawn", || {
        inner.shared_adverts().is_empty()
    })
    .await;
    s.t.agent
        .update_settings(SettingsUpdate {
            lan_enabled: Some(true),
            ..SettingsUpdate::default()
        })
        .await
        .unwrap();
    eventually("the printer to be advertised again", || {
        inner.shared_adverts().contains_key(&s.id)
    })
    .await;

    s.t.agent.set_printer_shared(&s.id, false).unwrap();
    assert!(inner.shared_adverts().is_empty());
    s.t.agent.set_printer_shared(&s.id, true).unwrap();
    assert!(!inner.shared_adverts().is_empty());
    s.t.agent.shutdown();
    assert!(inner.shared_adverts().is_empty());
    s.t.agent.shutdown();
    s.t.agent.set_printer_shared(&s.id, true).unwrap();
    assert!(
        inner.shared_adverts().is_empty(),
        "nothing is advertised after shutdown"
    );
}

#[tokio::test]
async fn sharing_is_an_ipc_only_printer_field() {
    let s = Shared::start().await;
    let printer = &s.t.agent.printers()[0];
    assert!(printer.shared);
    assert_eq!(serde_json::to_value(printer).unwrap()["shared"], true);
    let http = crate::printers::without_addresses(s.t.agent.printers());
    assert!(
        serde_json::to_value(&http[0])
            .unwrap()
            .get("shared")
            .is_none()
    );
    assert_eq!(
        s.t.agent
            .set_printer_shared("sys-missing", true)
            .unwrap_err()
            .code,
        ErrorCode::PrinterNotFound
    );
}

#[tokio::test]
async fn raw_printers_share_only_with_media() {
    let s = Shared::unshared().await;
    let agent = s.t.agent.clone();
    let raw = tokio::task::spawn_blocking(move || {
        agent.add_network_printer(crate::printers::NewNetworkPrinter {
            name: "Labels".to_owned(),
            host: "127.0.0.1".to_owned(),
            port: Some(9),
            protocol: None,
            path: None,
            profile: None,
        })
    })
    .await
    .unwrap()
    .unwrap();
    let err = s.t.agent.set_printer_shared(&raw.id, true).unwrap_err();
    assert_eq!(err.code, ErrorCode::MediaRequired);
    assert!(!s.t.agent.printers().iter().any(|p| p.shared));

    let with_media = crate::model::PrinterProfile {
        media: Some(crate::model::Media {
            width_mm: 100.0,
            height_mm: Some(150.0),
            gap_mm: 2.0,
        }),
        ..raw.profile.clone()
    };
    let update = |profile: crate::model::PrinterProfile| {
        let agent = s.t.agent.clone();
        let id = raw.id.clone();
        tokio::task::spawn_blocking(move || {
            agent
                .update_printer(
                    &id,
                    crate::printers::PrinterUpdate {
                        profile: Some(profile),
                        ..Default::default()
                    },
                )
                .unwrap()
        })
    };
    update(with_media).await.unwrap();
    s.t.agent.set_printer_shared(&raw.id, true).unwrap();
    let inner = s.t.agent.inner();
    assert!(inner.shared_adverts().contains_key(&raw.id));
    let kind = inner.shared_adverts()[&raw.id]
        .txt
        .iter()
        .find(|(k, _)| *k == "kind")
        .map(|(_, v)| v.clone());
    assert_eq!(kind.as_deref(), Some("label"));

    // Removing the media pauses the share: no advert, no printer.
    update(raw.profile.clone()).await.unwrap();
    eventually("the paused share to be withdrawn", || {
        inner.shared_adverts().is_empty()
    })
    .await;
    assert!(inner.shared_printer(&raw.id).is_none());
    assert!(
        s.t.agent
            .printers()
            .iter()
            .any(|p| p.id == raw.id && p.shared),
        "the share is remembered"
    );
}

#[tokio::test]
async fn prints_a_pdf_on_the_shared_printer() {
    let s = Shared::start().await;
    let pdf = crate::document::test_page_pdf();
    let document = Document::Pdf(pdf.clone());
    let (job, _) = s
        .client(move |target| ipp::print_document(&target, "Report", &document, &a4_settings()))
        .await
        .unwrap();
    assert!(job > 0);
    eventually("the document to reach the printer", || {
        !s.t.fake.documents().is_empty()
    })
    .await;
    let (printer, name, document, settings) = s.t.fake.documents().remove(0);
    assert_eq!((printer.as_str(), name.as_str()), ("Office", "Report"));
    assert_eq!(document, Document::Pdf(pdf));
    assert_eq!(settings.paper, PaperChoice::Id("a4".to_owned()));
    assert_eq!(settings.scale, Scale::Actual);
    let record = &s.t.agent.jobs()[0];
    assert_eq!(
        record.source,
        Source::Shared {
            client: "127.0.0.1".to_owned()
        }
    );
}

#[tokio::test]
async fn pwg_raster_prints_at_its_page_size() {
    let s = Shared::start().await;
    // A4 at 72 dpi: 595 x 842 pixels.
    let mut data = PWG_SYNC.to_vec();
    data.extend(pwg_header(Pixels::Gray8, 595, 842, 72));
    data.extend(white_lines(842));
    // The client sends it as application/octet-stream: detected.
    let job = s
        .client(move |target| ipp::print_raw(&target, "Raster", &data))
        .await
        .unwrap();
    assert!(job > 0);
    eventually("the document to reach the printer", || {
        !s.t.fake.documents().is_empty()
    })
    .await;
    let (_, _, document, settings) = s.t.fake.documents().remove(0);
    let Document::Pdf(pdf) = document else {
        panic!("the raster is printed as a PDF");
    };
    let pages = pdf_images(&pdf);
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].2, [0.0, 0.0, 595.0, 842.0], "actual size");
    assert!(pages[0].1.iter().all(|&b| b == 0xFF));
    assert_eq!(settings.paper, PaperChoice::Id("a4".to_owned()));
    assert_eq!(settings.scale, Scale::Actual);
}

#[tokio::test]
async fn urf_raster_prints_on_letter_paper() {
    let s = Shared::start().await;
    // Letter at 72 dpi: 612 x 792 pixels, sRGB, two copies.
    let mut data = URF_MAGIC.to_vec();
    data.extend(1u32.to_be_bytes());
    data.extend(urf_header(24, 1, 612, 792, 72));
    data.extend(white_lines(792));
    let answer = s
        .ipp(
            PRINT_JOB,
            vec![mime("image/urf")],
            vec![Attribute::new("copies", Value::Integer(2))],
            &data,
        )
        .await;
    assert_eq!(answer.code, 0, "{answer:?}");
    eventually("the document to reach the printer", || {
        !s.t.fake.documents().is_empty()
    })
    .await;
    let (_, _, document, settings) = s.t.fake.documents().remove(0);
    let Document::Pdf(pdf) = document else {
        panic!("the raster is printed as a PDF");
    };
    assert_eq!(pdf_images(&pdf)[0].2, [0.0, 0.0, 612.0, 792.0]);
    assert_eq!(settings.paper, PaperChoice::Id("letter".to_owned()));
    assert_eq!(settings.copies, 2);

    // Undecodable raster data is a document format error.
    let answer = s
        .ipp(
            PRINT_JOB,
            vec![mime("image/urf")],
            Vec::new(),
            b"UNIRAST\0junk",
        )
        .await;
    assert_eq!(answer.code, 0x0411);
    // An unsupported job attribute is reported and ignored.
    let answer = s
        .ipp(
            PRINT_JOB,
            vec![mime("application/pdf")],
            vec![Attribute::new("job-priority", Value::Integer(1))],
            &crate::document::test_page_pdf(),
        )
        .await;
    assert_eq!(answer.code, 0x0001);
    assert_eq!(answer.groups.last().unwrap().tag, 0x05);
}

#[tokio::test]
async fn create_job_and_send_document_map_job_states() {
    let s = Shared::start().await;
    // The spooler reports the first document printing, then it is gone
    // (printed).
    s.t.fake.script_job_states(
        1,
        [SpoolerJob::Present {
            status: vec![SpoolerJobStatus::Printing],
            printed: false,
            deleting: false,
        }],
    );
    let created = s.ipp(CREATE_JOB, Vec::new(), Vec::new(), &[]).await;
    assert_eq!(created.code, 0);
    let id = job_id(&created);
    let job = |id: i32| vec![Attribute::new("job-id", Value::Integer(id))];
    let pending = s.ipp(GET_JOB_ATTRIBUTES, job(id), Vec::new(), &[]).await;
    assert_eq!(job_state(&pending), (3, vec!["job-incoming".to_owned()]));

    // last-document is required.
    let mut operation = job(id);
    operation.push(mime("application/pdf"));
    let missing = s
        .ipp(
            SEND_DOCUMENT,
            operation.clone(),
            Vec::new(),
            &crate::document::test_page_pdf(),
        )
        .await;
    assert_eq!(missing.code, 0x0400);
    operation.push(Attribute::new("last-document", Value::Boolean(true)));
    let sent = s
        .ipp(
            SEND_DOCUMENT,
            operation,
            Vec::new(),
            &crate::document::test_page_pdf(),
        )
        .await;
    assert_eq!(sent.code, 0, "{sent:?}");
    eventually("the spooler to report printing", || {
        s.t.agent.jobs()[0].spooler.is_some()
    })
    .await;
    let job_u32 = u32::try_from(id).unwrap();
    let printing = s
        .client(move |target| ipp::job_state(&target, job_u32))
        .await
        .unwrap();
    assert_eq!(
        printing,
        SpoolerJob::Present {
            status: vec![SpoolerJobStatus::Printing],
            printed: false,
            deleting: false,
        }
    );
    eventually("the job to print", || {
        s.t.agent.jobs()[0].state == JobState::Printed
    })
    .await;
    let printed = s
        .client(move |target| ipp::job_state(&target, job_u32))
        .await
        .unwrap();
    assert!(matches!(printed, SpoolerJob::Present { printed: true, .. }));

    // A second document is refused; the job is done.
    let mut operation = job(id);
    operation.push(Attribute::new("last-document", Value::Boolean(true)));
    let again = s.ipp(SEND_DOCUMENT, operation, Vec::new(), b"%PDF").await;
    assert_eq!(again.code, 0x0404);

    // A job canceled before its document is canceled.
    let created = s.ipp(CREATE_JOB, Vec::new(), Vec::new(), &[]).await;
    let other = job_id(&created);
    assert_eq!(s.ipp(CANCEL_JOB, job(other), Vec::new(), &[]).await.code, 0);
    let other_u32 = u32::try_from(other).unwrap();
    let canceled = s
        .client(move |target| ipp::job_state(&target, other_u32))
        .await
        .unwrap();
    assert!(matches!(canceled, SpoolerJob::Ended { canceled: true, .. }));
    // Unknown jobs do not exist.
    let gone = s
        .client(|target| ipp::job_state(&target, 999))
        .await
        .unwrap();
    assert_eq!(gone, SpoolerJob::Gone);
}

#[tokio::test]
async fn identify_my_jobs_and_icon() {
    let s = Shared::start().await;
    let identified = s.ipp(0x003C, Vec::new(), Vec::new(), &[]).await;
    assert_eq!(identified.code, 0);

    let printed = s
        .ipp(
            PRINT_JOB,
            vec![mime("application/pdf")],
            Vec::new(),
            &crate::document::test_page_pdf(),
        )
        .await;
    let id = job_id(&printed);
    let jobs = |user: &str| {
        vec![
            Attribute::new("my-jobs", Value::Boolean(true)),
            Attribute::new("which-jobs", Value::Keyword("all".into())),
            Attribute::new("requesting-user-name", Value::Name(user.into())),
        ]
    };
    // The helper sends requesting-user-name "tester" first; a second one
    // would be ambiguous, so the other user gets a request of its own.
    let mine = s
        .ipp(0x000A, jobs("tester")[..2].to_vec(), Vec::new(), &[])
        .await;
    let ids: Vec<i32> = mine
        .groups
        .iter()
        .filter(|g| g.tag == group::JOB)
        .map(|g| g.attributes[0].values[0].as_int().unwrap())
        .collect();
    assert_eq!(ids, [id]);
    let other = Message {
        version: (2, 0),
        code: 0x000A,
        request_id: 3,
        groups: vec![Group {
            tag: group::OPERATION,
            attributes: [
                vec![
                    Attribute::new("attributes-charset", Value::Charset("utf-8".into())),
                    Attribute::new(
                        "attributes-natural-language",
                        Value::NaturalLanguage("en".into()),
                    ),
                    Attribute::new(
                        "printer-uri",
                        Value::Uri(format!("ipp://localhost/ipp/print/{}", s.id)),
                    ),
                ],
                jobs("someone-else"),
            ]
            .concat(),
        }],
    };
    let (status, body) = s.post("127.0.0.1", &other.encode().unwrap()).await;
    assert_eq!(status, 200);
    let (answer, _) = Message::decode(&body).unwrap();
    assert_eq!(answer.code, 0);
    assert!(answer.groups.iter().all(|g| g.tag != group::JOB));

    // The icon named by printer-icons.
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", s.port))
        .await
        .unwrap();
    stream
        .write_all(
            b"GET /ipp/icon.png HTTP/1.1\r\nHost: printer.local\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    assert!(response.starts_with(b"HTTP/1.1 200"));
    assert!(response.windows(8).any(|w| w == b"\x89PNG\r\n\x1a\n"));
}

#[tokio::test]
async fn failed_jobs_are_aborted() {
    let s = Shared::start().await;
    s.t.fake.script_job_states(
        1,
        [SpoolerJob::Ended {
            canceled: false,
            message: "paper jam".to_owned(),
        }],
    );
    let answer = s
        .ipp(
            PRINT_JOB,
            vec![mime("application/pdf")],
            Vec::new(),
            &crate::document::test_page_pdf(),
        )
        .await;
    let id = u32::try_from(job_id(&answer)).unwrap();
    eventually("the job to fail", || {
        s.t.agent.jobs()[0].state == JobState::Failed
    })
    .await;
    let state = s
        .client(move |target| ipp::job_state(&target, id))
        .await
        .unwrap();
    assert!(matches!(
        state,
        SpoolerJob::Ended {
            canceled: false,
            ..
        }
    ));
}

#[tokio::test]
async fn unshared_printers_and_lan_off_are_not_found() {
    let s = Shared::unshared().await;
    let err = s.client(|target| ipp::probe(&target)).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::IppRejected);
    assert!(err.message.contains("client-error-not-found"), "{err:?}");

    s.t.agent.set_printer_shared(&s.id, true).unwrap();
    assert!(s.client(|target| ipp::probe(&target)).await.is_ok());

    s.t.agent
        .update_settings(SettingsUpdate {
            lan_enabled: Some(false),
            ..SettingsUpdate::default()
        })
        .await
        .unwrap();
    let crate::ServiceStatus::Running {
        port, lan: false, ..
    } = s.t.agent.service()
    else {
        panic!("the loopback listener is not running");
    };
    let mut target = s.target();
    target.port = port;
    let err = tokio::task::spawn_blocking(move || ipp::probe(&target))
        .await
        .unwrap()
        .unwrap_err();
    assert!(err.message.contains("client-error-not-found"), "{err:?}");
    assert!(s.t.agent.printers()[0].shared, "sharing is remembered");
}

#[tokio::test]
async fn foreign_host_names_are_forbidden() {
    let s = Shared::start().await;
    let request = Message {
        version: (2, 0),
        code: GET_PRINTER_ATTRIBUTES,
        request_id: 1,
        groups: vec![Group {
            tag: group::OPERATION,
            attributes: vec![
                Attribute::new("attributes-charset", Value::Charset("utf-8".into())),
                Attribute::new(
                    "attributes-natural-language",
                    Value::NaturalLanguage("en".into()),
                ),
                Attribute::new(
                    "printer-uri",
                    Value::Uri(format!("ipp://localhost/ipp/print/{}", s.id)),
                ),
            ],
        }],
    }
    .encode()
    .unwrap();
    let (status, _) = s.post("printer.example.com", &request).await;
    assert_eq!(status, 403);
    for host in [
        "oneosx-1234.local.:19100",
        "Office-PC.local",
        "localhost",
        "[::1]:631",
    ] {
        let (status, body) = s.post(host, &request).await;
        assert_eq!(status, 200, "{host}");
        assert_eq!(Message::decode(&body).unwrap().0.code, 0, "{host}");
    }
    // A malformed request is an IPP error, not a crash.
    let (status, body) = s
        .post("127.0.0.1", b"\x02\x00\x00\x0b\x00\x00\x00\x09\x01")
        .await;
    assert_eq!(status, 200);
    let (answer, _) = Message::decode(&body).unwrap();
    assert_eq!((answer.code, answer.request_id), (0x0400, 9));
}

#[test]
fn host_check_allows_ip_literals_localhost_and_mdns_names() {
    for host in [
        "192.168.1.5",
        "192.168.1.5:19100",
        "[fe80::1]:631",
        "localhost:19100",
        "printer.local",
        "Kiyo-MacBook.local.:19100",
        "oneosx-ab12cd34.local",
    ] {
        assert!(super::host_allowed(host), "{host}");
    }
    for host in [
        "",
        "example.com",
        "printer.local.example.com",
        ".local",
        "evil.com:19100",
        "printer.local:99999",
        "a..local",
        "printer.localhost",
    ] {
        assert!(!super::host_allowed(host), "{host}");
    }
}

#[test]
fn instance_names_are_unique_and_short() {
    let mut taken = std::collections::HashSet::new();
    assert_eq!(
        super::instance_name("Office", &mut taken),
        "Office (oneosx)"
    );
    assert_eq!(
        super::instance_name("office", &mut taken),
        "office 2 (oneosx)"
    );
    let long = "打".repeat(40);
    let name = super::instance_name(&long, &mut taken);
    assert!(name.len() <= 63 && name.ends_with(" (oneosx)"));
}

#[tokio::test]
async fn incoming_jobs_time_out_without_a_document() {
    let s = Shared::start().await;
    let created = s.ipp(CREATE_JOB, Vec::new(), Vec::new(), &[]).await;
    let id = job_id(&created);
    {
        let inner = s.t.agent.inner();
        let mut jobs = crate::agent::lock(&inner.share.jobs);
        jobs.expire(std::time::Instant::now() + Duration::from_secs(61));
    }
    let answer = s
        .ipp(
            GET_JOB_ATTRIBUTES,
            vec![Attribute::new("job-id", Value::Integer(id))],
            Vec::new(),
            &[],
        )
        .await;
    assert_eq!(job_state(&answer).0, 8);
}

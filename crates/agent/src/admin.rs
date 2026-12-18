//! Admin commands shared by the desktop IPC (`src-tauri/src/commands.rs`)
//! and the headless server's admin API (`crates/server`). Commands that are
//! a plain [`Agent`] call are called directly by both; this module holds
//! the ones with logic of their own. Shapes are mirrored in `ui/src/api.ts`.

use std::time::Duration;

use serde::Serialize;

use crate::bluetooth::BluetoothStatus;
use crate::discovery::DiscoveredPrinter;
use crate::error::{AgentError, ErrorCode};
use crate::job::{JobContent, JobRecord, JobRequest, OutputKind, Source};
use crate::model::{Barcode, BarcodeKind, Capabilities, CommandLanguage, LabelTemplate};
use crate::printers::{
    BluetoothGattService, BluetoothPrinter, NewBluetoothPrinter, NewNetworkPrinter, Printer,
    PrinterUpdate,
};
use crate::{Agent, ServiceStatus, UpdateStatus};

type Result<T, E = AgentError> = std::result::Result<T, E>;

/// Mirrored by `Overview` in `ui/src/api.ts`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    pub version: &'static str,
    pub service: ServiceStatus,
    pub bluetooth: BluetoothStatus,
    pub data_dir: String,
    pub portable: bool,
    /// Outcome of the last update check; later ones come as `update` events.
    pub update: UpdateStatus,
}

pub fn overview(agent: &Agent) -> Overview {
    Overview {
        version: crate::VERSION,
        service: agent.service(),
        bluetooth: agent.bluetooth(),
        update: agent.update(),
        data_dir: agent.data_dir().display().to_string(),
        portable: agent.portable(),
    }
}

/// Document capabilities of a printer (papers, trays, duplex, color, dpi).
/// The first query can call the OS spooler, so it runs on the blocking
/// pool.
pub async fn capabilities(agent: &Agent, id: String) -> Result<Capabilities> {
    let agent = agent.clone();
    blocking(move || agent.capabilities(&id)).await
}

/// Adding an IPP printer queries it over the network first.
pub async fn add_network_printer(agent: &Agent, printer: NewNetworkPrinter) -> Result<Printer> {
    let agent = agent.clone();
    blocking(move || agent.add_network_printer(printer)).await
}

pub async fn update_printer(agent: &Agent, id: String, update: PrinterUpdate) -> Result<Printer> {
    let agent = agent.clone();
    blocking(move || agent.update_printer(&id, update)).await
}

/// Prints the calibration page ([`Agent::print_calibration_page`]). Reading
/// the default paper can call the OS spooler, so it runs on the blocking
/// pool.
pub async fn print_calibration_page(agent: &Agent, id: String) -> Result<JobRecord> {
    let agent = agent.clone();
    blocking(move || agent.print_calibration_page(&id)).await
}

/// Bytes of a command output shown as text by [`job_output_view`].
const OUTPUT_TEXT_BYTES: usize = 64 * 1024;

/// Mirrored by `JobOutput` in `ui/src/api.ts`: what `job_output` returns.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobOutputView {
    pub kind: OutputKind,
    pub size: u64,
    /// `commands` only: the first 64 KiB as text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// `text` stops before the end of the output.
    pub truncated: bool,
}

/// What a job sent to its printer, with the start of command-language
/// output as readable text: valid UTF-8 runs are kept, other bytes and
/// control characters (except `\n`, `\r`, `\t`) are written as `\xNN`.
///
/// Errors: `job_not_found`, `output_unavailable` when none is kept.
pub fn job_output_view(agent: &Agent, id: &str) -> Result<JobOutputView> {
    let (info, bytes) = agent.job_output(id, None)?;
    let (text, truncated) = match info.kind {
        OutputKind::Commands => {
            let shown = &bytes[..bytes.len().min(OUTPUT_TEXT_BYTES)];
            (Some(command_text(shown)), bytes.len() > OUTPUT_TEXT_BYTES)
        }
        OutputKind::Pdf | OutputKind::Image => (None, false),
    };
    Ok(JobOutputView {
        kind: info.kind,
        size: info.size,
        text,
        truncated,
    })
}

/// `bytes` as text: valid UTF-8 runs are kept, other bytes and control
/// characters (except `\n`, `\r`, `\t`) are written as `\xNN`.
fn command_text(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                push_readable(&mut out, valid);
                break;
            }
            Err(err) => {
                let (valid, after) = rest.split_at(err.valid_up_to());
                if let Ok(valid) = std::str::from_utf8(valid) {
                    push_readable(&mut out, valid);
                }
                let invalid = err.error_len().unwrap_or(after.len());
                for &byte in &after[..invalid] {
                    push_escape(&mut out, byte);
                }
                rest = &after[invalid..];
            }
        }
    }
    out
}

fn push_readable(out: &mut String, valid: &str) {
    for ch in valid.chars() {
        if ch.is_control() && !matches!(ch, '\n' | '\r' | '\t') {
            let mut buffer = [0u8; 4];
            for &byte in ch.encode_utf8(&mut buffer).as_bytes() {
                push_escape(out, byte);
            }
        } else {
            out.push(ch);
        }
    }
}

fn push_escape(out: &mut String, byte: u8) {
    use std::fmt::Write as _;
    let _ = write!(out, "\\x{byte:02X}");
}

/// Default and bounds of the `seconds` argument of [`discover_printers`].
const DISCOVERY_DEFAULT_SECONDS: u64 = 4;
const DISCOVERY_SECONDS: std::ops::RangeInclusive<u64> = 1..=15;

/// Browses the LAN (mDNS) for network printers for `seconds` (default 4,
/// 1..=15). Nothing is added.
pub async fn discover_printers(
    agent: &Agent,
    seconds: Option<u64>,
) -> Result<Vec<DiscoveredPrinter>> {
    let seconds = seconds.unwrap_or(DISCOVERY_DEFAULT_SECONDS);
    if !DISCOVERY_SECONDS.contains(&seconds) {
        return Err(AgentError::new(
            ErrorCode::BadRequest,
            format!("seconds must be within 1..=15, got {seconds}"),
        ));
    }
    agent.discover_printers(Duration::from_secs(seconds)).await
}

/// One-shot BLE GATT discovery. Bluetooth Classic/SPP printers are unsupported.
pub async fn discover_bluetooth_printers(
    agent: &Agent,
    seconds: Option<u64>,
) -> Result<Vec<BluetoothPrinter>> {
    let seconds = seconds.unwrap_or(DISCOVERY_DEFAULT_SECONDS);
    if !DISCOVERY_SECONDS.contains(&seconds) {
        return Err(AgentError::new(
            ErrorCode::BadRequest,
            format!("seconds must be within 1..=15, got {seconds}"),
        ));
    }
    agent
        .discover_bluetooth_printers(Duration::from_secs(seconds))
        .await
}

/// Lists GATT characteristics for the explicitly selected BLE device.
pub async fn bluetooth_gatt(agent: &Agent, device_id: String) -> Result<Vec<BluetoothGattService>> {
    agent.bluetooth_gatt(&device_id).await
}

/// Probes the selected BLE GATT characteristic before adding it.
pub async fn add_bluetooth_printer(agent: &Agent, printer: NewBluetoothPrinter) -> Result<Printer> {
    agent.add_bluetooth_printer(printer).await
}

/// Runs a blocking agent call on the blocking pool.
async fn blocking<T: Send + 'static>(
    call: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(call)
        .await
        .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?
}

/// Test label size without media in the profile; also the label height on
/// continuous rolls.
const TEST_LABEL_WIDTH_MM: f32 = 60.0;
const TEST_LABEL_HEIGHT_MM: f32 = 40.0;
/// Upper bounds of `LabelTemplate` (media may be larger).
const TEST_LABEL_MAX_WIDTH_MM: f32 = 200.0;
const TEST_LABEL_MAX_HEIGHT_MM: f32 = 400.0;

/// Printers with a command language get a label titled `title` that shows
/// the printer is reachable and its profile (language, dpi, encoding) is
/// right: sized to the profile's media when set (within the label template
/// limits), else 60x40 mm. Other printers get the document test page
/// ([`Agent::test_page`]), a one-page A4 PDF.
pub fn test_print(agent: &Agent, id: &str, title: &str) -> Result<JobRecord> {
    let printer = agent
        .printers()
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| AgentError::new(ErrorCode::PrinterNotFound, format!("no printer {id:?}")))?;
    let profile = &printer.profile;
    if profile.language == CommandLanguage::None {
        return agent.test_page(id);
    }
    let (width_mm, height_mm, gap_mm) = match profile.media {
        Some(media) => (
            media.width_mm.min(TEST_LABEL_MAX_WIDTH_MM),
            media.height_mm.map_or(TEST_LABEL_HEIGHT_MM, |height| {
                height.min(TEST_LABEL_MAX_HEIGHT_MM)
            }),
            // Continuous rolls have no gap.
            if media.height_mm.is_some() {
                media.gap_mm
            } else {
                0.0
            },
        ),
        None => (TEST_LABEL_WIDTH_MM, TEST_LABEL_HEIGHT_MM, 3.0),
    };
    let label = LabelTemplate {
        width_mm,
        height_mm,
        gap_mm,
        title: Some(title.to_owned()),
        barcode: Some(Barcode {
            value: "ONEOSX-TEST".to_owned(),
            kind: BarcodeKind::Code128,
        }),
        lines: vec![format!(
            "{} dpi · {}",
            profile.dpi,
            profile.encoding.to_ascii_uppercase()
        )],
    };
    agent.submit(
        JobRequest {
            printer: Some(id.to_owned()),
            content: JobContent::Label { label },
            copies: None,
            idempotency_key: None,
            document_name: Some(title.to_owned()),
            options: None,
        },
        Source::Local,
    )
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    use super::*;
    use crate::job::JobState;
    use crate::model::PrinterState;
    use crate::testing::{FakeSystem, TestAgent, eventually};

    #[test]
    fn command_text_keeps_utf8_and_escapes_other_bytes() {
        let mut bytes = b"TEXT hello\r\n\t".to_vec();
        bytes.extend_from_slice("中文".as_bytes());
        // NUL, ESC, DEL, an invalid byte and a truncated UTF-8 sequence.
        bytes.extend_from_slice(&[0x00, 0x1b, 0x7f, 0xff, 0xc3]);
        let text = command_text(&bytes);
        assert!(text.starts_with("TEXT hello\r\n\t中文"), "{text}");
        assert!(text.ends_with("\\x00\\x1B\\x7F\\xFF\\xC3"), "{text}");
        // Other printable Unicode stays as it is.
        assert_eq!(command_text("é→".as_bytes()), "é→");
    }

    #[tokio::test]
    async fn output_view_shows_command_text_and_truncation() {
        let t = TestAgent::start(FakeSystem::new(&[("A", PrinterState::Ready)])).await;
        let submit = |data: Vec<u8>| {
            let request = JobRequest {
                printer: None,
                content: JobContent::Raw {
                    data: STANDARD.encode(&data),
                },
                copies: None,
                idempotency_key: None,
                document_name: None,
                options: None,
            };
            t.agent.submit(request, Source::Local).unwrap()
        };

        // 100 KiB of commands: the first 64 KiB are shown as text.
        let record = submit(vec![b'A'; 100 * 1024]);
        eventually("the long job to print", || {
            t.agent
                .jobs()
                .iter()
                .any(|r| r.id == record.id && r.state == JobState::Printed)
        })
        .await;
        let view = job_output_view(&t.agent, &record.id).unwrap();
        assert_eq!(view.kind, OutputKind::Commands);
        assert_eq!(view.size, 100 * 1024);
        assert!(view.truncated);
        let text = view.text.as_deref().unwrap();
        assert_eq!(text.len(), 64 * 1024);
        assert!(text.bytes().all(|byte| byte == b'A'));
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "kind": "commands",
                "size": 100 * 1024,
                "text": text,
                "truncated": true,
            })
        );

        // A short command output is shown whole.
        let record = submit(b"\x1b@hi\r\n".to_vec());
        eventually("the short job to print", || {
            t.agent
                .jobs()
                .iter()
                .any(|r| r.id == record.id && r.state == JobState::Printed)
        })
        .await;
        let view = job_output_view(&t.agent, &record.id).unwrap();
        assert!(!view.truncated);
        assert_eq!(view.text.as_deref(), Some("\\x1B@hi\r\n"));

        // A PDF has no text preview.
        let record = t
            .agent
            .test_page(&crate::ids::system_printer_id("A"))
            .unwrap();
        eventually("the PDF job to print", || {
            t.agent
                .jobs()
                .iter()
                .any(|r| r.id == record.id && r.state == JobState::Printed)
        })
        .await;
        let view = job_output_view(&t.agent, &record.id).unwrap();
        assert_eq!(view.kind, OutputKind::Pdf);
        assert_eq!(view.text, None);
        assert!(!view.truncated);
        let json = serde_json::to_value(&view).unwrap();
        assert!(json.get("text").is_none(), "{json}");

        assert_eq!(
            job_output_view(&t.agent, "job_missing").unwrap_err().code,
            ErrorCode::JobNotFound
        );
    }
}

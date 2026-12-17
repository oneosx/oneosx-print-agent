//! Admin commands shared by the desktop IPC (`src-tauri/src/commands.rs`)
//! and the headless server's admin API (`crates/server`). Commands that are
//! a plain [`Agent`] call are called directly by both; this module holds
//! the ones with logic of their own. Shapes are mirrored in `ui/src/api.ts`.

use std::time::Duration;

use serde::Serialize;

use crate::bluetooth::BluetoothStatus;
use crate::discovery::DiscoveredPrinter;
use crate::error::{AgentError, ErrorCode};
use crate::job::{JobContent, JobRecord, JobRequest, Source};
use crate::model::{Barcode, BarcodeKind, Capabilities, CommandLanguage, LabelTemplate};
use crate::printers::{NewNetworkPrinter, Printer, PrinterUpdate};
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

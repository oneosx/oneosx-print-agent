//! Test doubles and helpers shared by the unit tests.

use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use tokio::sync::watch;

use crate::agent::{
    Agent, AgentOptions, Backends, BluetoothStarter, StaticAssets, StatusSink, lock,
};
use crate::bluetooth::BluetoothStatus;
use crate::bluetooth_printer::BluetoothPrinterClient;
use crate::error::{AgentError, ErrorCode};
use crate::ipp::{IppPrinterInfo, IppTarget};
use crate::model::{Capabilities, Paper, PrinterState, PrinterStatus};
use crate::printers::{BluetoothGattService, BluetoothPrinter, IppClient};
use crate::render::{HtmlPage, HtmlRenderer};
use crate::system::{
    Document, DocumentOutcome, DocumentSettings, SpoolerJob, SystemPrinter, SystemPrinters,
};
use crate::update::ManifestSource;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sent {
    pub printer: String,
    pub document: String,
    pub data: Vec<u8>,
}

#[derive(Default)]
struct FakeState {
    printers: Vec<SystemPrinter>,
    sent: Vec<Sent>,
    blocked: HashSet<String>,
    /// Printers with a `send_raw` call in progress.
    sending: Vec<String>,
    documents: Vec<(String, String, Document, DocumentSettings)>,
    /// Scripted spooler results per job id; used once each, then the
    /// standing result (default `Gone`).
    job_states:
        std::collections::HashMap<u32, std::collections::VecDeque<Result<SpoolerJob, AgentError>>>,
    standing_job_states: std::collections::HashMap<u32, Result<SpoolerJob, AgentError>>,
    /// Whether capabilities report document support (default true).
    documents_supported: bool,
    next_job: u32,
}

/// Scriptable system printers. `send_raw` for a blocked printer waits until
/// it is unblocked, simulating a slow spooler.
#[derive(Default)]
pub(crate) struct FakeSystem {
    state: Mutex<FakeState>,
    changed: Condvar,
}

impl FakeSystem {
    /// The first printer is the OS default.
    pub(crate) fn new(printers: &[(&str, PrinterState)]) -> Arc<Self> {
        let fake = Self::default();
        lock(&fake.state).printers = printers
            .iter()
            .enumerate()
            .map(|(i, (name, state))| SystemPrinter {
                name: (*name).to_owned(),
                display_name: (*name).to_owned(),
                is_default: i == 0,
                status: PrinterStatus {
                    state: *state,
                    details: Vec::new(),
                    spooler_jobs: Some(0),
                },
                driver: None,
                port: None,
            })
            .collect();
        lock(&fake.state).documents_supported = true;
        Arc::new(fake)
    }

    pub(crate) fn set_state(&self, name: &str, state: PrinterState) {
        let mut fake = lock(&self.state);
        if let Some(printer) = fake.printers.iter_mut().find(|p| p.name == name) {
            printer.status.state = state;
        }
    }

    pub(crate) fn block(&self, name: &str) {
        lock(&self.state).blocked.insert(name.to_owned());
    }

    pub(crate) fn unblock_all(&self) {
        lock(&self.state).blocked.clear();
        self.changed.notify_all();
    }

    pub(crate) fn sent(&self) -> Vec<Sent> {
        lock(&self.state).sent.clone()
    }

    pub(crate) fn is_sending(&self, name: &str) -> bool {
        lock(&self.state).sending.iter().any(|n| n == name)
    }

    #[allow(dead_code)]
    pub(crate) fn without_documents(&self) {
        lock(&self.state).documents_supported = false;
    }

    /// Documents handed to `print_document`, in order.
    #[allow(dead_code)]
    pub(crate) fn documents(&self) -> Vec<(String, String, Document, DocumentSettings)> {
        lock(&self.state).documents.clone()
    }

    /// Scripts the answers of `job_state` for the next job id. After the
    /// script runs out the job is `Gone`.
    #[allow(dead_code)]
    pub(crate) fn script_job_states(
        &self,
        job_id: u32,
        states: impl IntoIterator<Item = SpoolerJob>,
    ) {
        self.script_job_results(job_id, states.into_iter().map(Ok));
    }

    /// Scripts the results of `job_state`, including errors to retry.
    #[allow(dead_code)]
    pub(crate) fn script_job_results(
        &self,
        job_id: u32,
        states: impl IntoIterator<Item = Result<SpoolerJob, AgentError>>,
    ) {
        lock(&self.state)
            .job_states
            .insert(job_id, states.into_iter().collect());
    }

    /// What `job_state` answers for `job_id` once its script ran out.
    #[allow(dead_code)]
    pub(crate) fn hold_job_state(&self, job_id: u32, result: Result<SpoolerJob, AgentError>) {
        lock(&self.state).standing_job_states.insert(job_id, result);
    }
}

fn default_capabilities() -> Capabilities {
    let paper = |id: &str, name: &str, w: f32, h: f32| Paper {
        id: id.to_owned(),
        name: name.to_owned(),
        width_mm: w,
        height_mm: h,
    };
    Capabilities {
        documents: true,
        papers: vec![
            paper("a4", "A4", 210.0, 297.0),
            paper("letter", "Letter", 215.9, 279.4),
        ],
        default_paper: Some("a4".to_owned()),
        custom_paper: true,
        trays: vec![crate::model::Tray {
            id: "auto".to_owned(),
            name: "Automatic".to_owned(),
        }],
        duplex: true,
        color: true,
        dpi: Some(300),
    }
}

impl SystemPrinters for Arc<FakeSystem> {
    fn list(&self) -> Result<Vec<SystemPrinter>, AgentError> {
        Ok(lock(&self.state).printers.clone())
    }

    fn send_raw(
        &self,
        printer_name: &str,
        document_name: &str,
        data: &[u8],
    ) -> Result<Option<u32>, AgentError> {
        let mut fake = lock(&self.state);
        if !fake.printers.iter().any(|p| p.name == printer_name) {
            return Err(AgentError::new(ErrorCode::PrinterNotFound, printer_name));
        }
        fake.sending.push(printer_name.to_owned());
        while fake.blocked.contains(printer_name) {
            fake = self
                .changed
                .wait(fake)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        fake.sending.retain(|n| n != printer_name);
        fake.sent.push(Sent {
            printer: printer_name.to_owned(),
            document: document_name.to_owned(),
            data: data.to_vec(),
        });
        Ok(Some(u32::try_from(fake.sent.len()).unwrap_or(u32::MAX)))
    }

    fn capabilities(&self, printer_name: &str) -> Result<Capabilities, AgentError> {
        let fake = lock(&self.state);
        if !fake.printers.iter().any(|p| p.name == printer_name) {
            return Err(AgentError::new(ErrorCode::PrinterNotFound, printer_name));
        }
        Ok(Capabilities {
            documents: fake.documents_supported,
            ..default_capabilities()
        })
    }

    fn print_document(
        &self,
        printer_name: &str,
        document_name: &str,
        document: &Document,
        settings: &DocumentSettings,
    ) -> Result<DocumentOutcome, AgentError> {
        let mut fake = lock(&self.state);
        if !fake.printers.iter().any(|p| p.name == printer_name) {
            return Err(AgentError::new(ErrorCode::PrinterNotFound, printer_name));
        }
        fake.next_job += 1;
        let job_id = fake.next_job;
        fake.documents.push((
            printer_name.to_owned(),
            document_name.to_owned(),
            document.clone(),
            settings.clone(),
        ));
        Ok(DocumentOutcome {
            job_id: Some(job_id),
            pages: Some(1),
        })
    }

    fn job_state(&self, printer_name: &str, job_id: u32) -> Result<SpoolerJob, AgentError> {
        let mut fake = lock(&self.state);
        if !fake.printers.iter().any(|p| p.name == printer_name) {
            return Err(AgentError::new(ErrorCode::PrinterNotFound, printer_name));
        }
        let next = fake
            .job_states
            .get_mut(&job_id)
            .and_then(std::collections::VecDeque::pop_front);
        next.or_else(|| fake.standing_job_states.get(&job_id).cloned())
            .unwrap_or(Ok(SpoolerJob::Gone))
    }
}

/// What a fake IPP printer received.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum IppSent {
    Document {
        target: IppTarget,
        name: String,
        document: Document,
        settings: DocumentSettings,
    },
    Raw {
        target: IppTarget,
        name: String,
        data: Vec<u8>,
    },
}

#[derive(Default)]
struct FakeIppState {
    probe: Option<Result<IppPrinterInfo, AgentError>>,
    probes: Vec<IppTarget>,
    sent: Vec<IppSent>,
    /// `job_state` answers, used once each; then the job is completed.
    job_states: VecDeque<Result<SpoolerJob, AgentError>>,
    next_job: u32,
}

/// A scriptable IPP printer: probes answer with [`FakeIpp::answer`],
/// documents and bytes are recorded, job states are scripted.
#[derive(Default)]
pub(crate) struct FakeIpp {
    state: Mutex<FakeIppState>,
}

impl FakeIpp {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The `probe` result from now on.
    pub(crate) fn answer(&self, result: Result<IppPrinterInfo, AgentError>) {
        lock(&self.state).probe = Some(result);
    }

    pub(crate) fn probes(&self) -> Vec<IppTarget> {
        lock(&self.state).probes.clone()
    }

    pub(crate) fn sent(&self) -> Vec<IppSent> {
        lock(&self.state).sent.clone()
    }

    pub(crate) fn script_job_states(
        &self,
        states: impl IntoIterator<Item = Result<SpoolerJob, AgentError>>,
    ) {
        lock(&self.state).job_states = states.into_iter().collect();
    }

    fn job(&self, sent: IppSent) -> u32 {
        let mut state = lock(&self.state);
        state.sent.push(sent);
        state.next_job += 1;
        state.next_job
    }
}

/// An A4 office printer as `Get-Printer-Attributes` would describe it.
pub(crate) fn ipp_info(pin: Option<&str>) -> IppPrinterInfo {
    IppPrinterInfo {
        name: Some("Office".to_owned()),
        model: Some("HP LaserJet M404".to_owned()),
        status: PrinterStatus {
            state: PrinterState::Ready,
            details: Vec::new(),
            spooler_jobs: None,
        },
        capabilities: Capabilities {
            dpi: Some(600),
            ..default_capabilities()
        },
        formats: vec!["application/pdf".to_owned()],
        pin: pin.map(str::to_owned),
    }
}

impl IppClient for FakeIpp {
    fn probe(&self, target: &IppTarget) -> Result<IppPrinterInfo, AgentError> {
        let mut state = lock(&self.state);
        state.probes.push(target.clone());
        state.probe.clone().unwrap_or_else(|| {
            Err(AgentError::new(
                ErrorCode::ConnectFailed,
                "no fake IPP printer",
            ))
        })
    }

    fn print_document(
        &self,
        target: &IppTarget,
        document_name: &str,
        document: &Document,
        settings: &DocumentSettings,
    ) -> Result<(u32, Option<u32>), AgentError> {
        let id = self.job(IppSent::Document {
            target: target.clone(),
            name: document_name.to_owned(),
            document: document.clone(),
            settings: settings.clone(),
        });
        Ok((id, Some(1)))
    }

    fn print_raw(
        &self,
        target: &IppTarget,
        document_name: &str,
        data: &[u8],
    ) -> Result<u32, AgentError> {
        Ok(self.job(IppSent::Raw {
            target: target.clone(),
            name: document_name.to_owned(),
            data: data.to_vec(),
        }))
    }

    fn job_state(&self, _target: &IppTarget, _job_id: u32) -> Result<SpoolerJob, AgentError> {
        lock(&self.state)
            .job_states
            .pop_front()
            .unwrap_or(Ok(SpoolerJob::Present {
                status: Vec::new(),
                printed: true,
                deleting: false,
            }))
    }
}

#[derive(Default)]
struct FakeBleState {
    devices: Vec<BluetoothPrinter>,
    services: std::collections::HashMap<String, Vec<BluetoothGattService>>,
    sends: Vec<(String, String, String, Vec<u8>)>,
    failure: Option<AgentError>,
}

/// BLE printer client without a radio: discovery, GATT listing and writes are
/// scripted and recorded.
#[derive(Default)]
pub(crate) struct FakeBle {
    state: Mutex<FakeBleState>,
}

impl FakeBle {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn devices(&self, devices: Vec<BluetoothPrinter>) {
        lock(&self.state).devices = devices;
    }

    pub(crate) fn services(&self, device_id: &str, services: Vec<BluetoothGattService>) {
        lock(&self.state)
            .services
            .insert(device_id.to_owned(), services);
    }

    pub(crate) fn fail_with(&self, error: Option<AgentError>) {
        lock(&self.state).failure = error;
    }

    pub(crate) fn sent(&self) -> Vec<(String, String, String, Vec<u8>)> {
        lock(&self.state).sends.clone()
    }
}

impl BluetoothPrinterClient for FakeBle {
    fn discover(&self, _duration: Duration) -> Result<Vec<BluetoothPrinter>, AgentError> {
        Ok(lock(&self.state).devices.clone())
    }

    fn gatt(&self, device_id: &str) -> Result<Vec<BluetoothGattService>, AgentError> {
        Ok(lock(&self.state)
            .services
            .get(device_id)
            .cloned()
            .unwrap_or_default())
    }

    fn probe(
        &self,
        _device_id: &str,
        _service_uuid: &str,
        _characteristic_uuid: &str,
    ) -> Result<(), AgentError> {
        if let Some(error) = lock(&self.state).failure.clone() {
            return Err(error);
        }
        Ok(())
    }

    fn send(
        &self,
        device_id: &str,
        service_uuid: &str,
        characteristic_uuid: &str,
        bytes: &[u8],
    ) -> Result<(), AgentError> {
        let mut state = lock(&self.state);
        if let Some(error) = state.failure.clone() {
            return Err(error);
        }
        state.sends.push((
            device_id.to_owned(),
            service_uuid.to_owned(),
            characteristic_uuid.to_owned(),
            bytes.to_vec(),
        ));
        Ok(())
    }
}

#[derive(Default)]
struct FakeBluetoothState {
    failure: Option<AgentError>,
    router: Option<axum::Router>,
    name: Option<String>,
    on_status: Option<StatusSink>,
    starts: usize,
}

/// Bluetooth without a radio: records what the agent hands to the service,
/// counts running services and can fail to start.
#[derive(Default)]
pub(crate) struct FakeBluetooth {
    state: Mutex<FakeBluetoothState>,
    running: Arc<AtomicUsize>,
}

/// Counts as running until dropped.
struct FakeService(Arc<AtomicUsize>);

impl Drop for FakeService {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl FakeBluetooth {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn starter(self: &Arc<Self>) -> BluetoothStarter {
        let fake = Arc::clone(self);
        Arc::new(move |router, _runtime, name: &str, on_status| {
            let mut state = lock(&fake.state);
            state.starts += 1;
            if let Some(error) = state.failure.clone() {
                return Err(error);
            }
            state.router = Some(router);
            state.name = Some(name.to_owned());
            state.on_status = Some(on_status);
            fake.running.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeService(Arc::clone(&fake.running))) as Box<dyn Send>)
        })
    }

    /// Makes the next starts fail (or succeed again with `None`).
    pub(crate) fn fail_with(&self, error: Option<AgentError>) {
        lock(&self.state).failure = error;
    }

    pub(crate) fn running(&self) -> usize {
        self.running.load(Ordering::SeqCst)
    }

    pub(crate) fn starts(&self) -> usize {
        lock(&self.state).starts
    }

    pub(crate) fn name(&self) -> Option<String> {
        lock(&self.state).name.clone()
    }

    /// The router the latest service dispatches requests to.
    pub(crate) fn router(&self) -> Option<axum::Router> {
        lock(&self.state).router.clone()
    }

    /// Reports a status as the latest service would.
    pub(crate) fn report(&self, status: BluetoothStatus) {
        let sink = lock(&self.state).on_status.clone();
        if let Some(sink) = sink {
            sink(status);
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HtmlCall {
    pub html: String,
    pub page: HtmlPage,
    pub timeout: Duration,
}

/// Records every HTML render request and returns a scripted result.
pub(crate) struct FakeHtmlRenderer {
    result: Mutex<Result<Vec<u8>, AgentError>>,
    calls: Mutex<Vec<HtmlCall>>,
}

impl FakeHtmlRenderer {
    pub(crate) fn new(result: Result<Vec<u8>, AgentError>) -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(result),
            calls: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn ok(pdf: Vec<u8>) -> Arc<Self> {
        Self::new(Ok(pdf))
    }

    pub(crate) fn failing(error: AgentError) -> Arc<Self> {
        Self::new(Err(error))
    }

    pub(crate) fn calls(&self) -> Vec<HtmlCall> {
        lock(&self.calls).clone()
    }
}

impl HtmlRenderer for FakeHtmlRenderer {
    fn render(&self, html: &str, page: HtmlPage, timeout: Duration) -> Result<Vec<u8>, AgentError> {
        lock(&self.calls).push(HtmlCall {
            html: html.to_owned(),
            page,
            timeout,
        });
        lock(&self.result).clone()
    }
}

pub(crate) struct FakeAssets;

impl StaticAssets for FakeAssets {
    fn get(&self, path: &str) -> Option<(Cow<'static, [u8]>, String)> {
        match path {
            "mobile.html" => Some((
                Cow::Borrowed(b"<!doctype html>phone"),
                "text/html; charset=utf-8".to_owned(),
            )),
            "assets/app.js" => Some((
                Cow::Owned(b"console.log(1)".to_vec()),
                "text/javascript".to_owned(),
            )),
            _ => None,
        }
    }
}

/// Answers update checks: the running version until [`Self::publish`].
pub(crate) struct FakeReleases {
    answer: Mutex<Result<Vec<u8>, String>>,
}

impl FakeReleases {
    fn new() -> Arc<Self> {
        let releases = Arc::new(Self {
            answer: Mutex::new(Err(String::new())),
        });
        releases.publish(crate::VERSION);
        releases
    }

    pub(crate) fn publish(&self, version: &str) {
        let manifest = serde_json::json!({
            "version": version,
            "url": format!("https://github.com/oneosx/oneosx-print-agent/releases/tag/v{version}"),
        });
        *lock(&self.answer) = Ok(manifest.to_string().into_bytes());
    }

    pub(crate) fn fail(&self, message: &str) {
        *lock(&self.answer) = Err(message.to_owned());
    }

    fn source(self: &Arc<Self>) -> ManifestSource {
        let releases = Arc::clone(self);
        Arc::new(move || lock(&releases.answer).clone())
    }
}

/// An agent on a temporary data dir, listening on an OS-assigned loopback
/// port. Unblocks the fake spooler on drop so blocked threads never keep
/// the test runtime alive.
pub(crate) struct TestAgent {
    pub agent: Agent,
    pub fake: Arc<FakeSystem>,
    pub ipp: Arc<FakeIpp>,
    pub bluetooth: Arc<FakeBluetooth>,
    pub ble: Arc<FakeBle>,
    pub releases: Arc<FakeReleases>,
    pub dir: tempfile::TempDir,
    /// Keeps routers built by [`TestAgent::router`] from shutting down.
    shutdown: watch::Sender<bool>,
}

impl TestAgent {
    pub(crate) async fn start(fake: Arc<FakeSystem>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self::start_in(fake, dir).await
    }

    pub(crate) async fn start_in(fake: Arc<FakeSystem>, dir: tempfile::TempDir) -> Self {
        Self::start_in_with(fake, dir, None).await
    }

    pub(crate) async fn start_with_html(
        fake: Arc<FakeSystem>,
        html: Arc<dyn HtmlRenderer>,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self::start_in_with(fake, dir, Some(html)).await
    }

    async fn start_in_with(
        fake: Arc<FakeSystem>,
        dir: tempfile::TempDir,
        html: Option<Arc<dyn HtmlRenderer>>,
    ) -> Self {
        let ipp = FakeIpp::new();
        let bluetooth = FakeBluetooth::new();
        let ble = FakeBle::new();
        let releases = FakeReleases::new();
        let agent = Agent::start_with(
            AgentOptions {
                data_dir: dir.path().to_path_buf(),
                system: Box::new(Arc::clone(&fake)),
                assets: Some(Arc::new(FakeAssets)),
                html,
                server: None,
                design: true,
            },
            vec![0],
            Backends {
                ipp: Arc::clone(&ipp) as Arc<dyn IppClient>,
                bluetooth: bluetooth.starter(),
                ble: Arc::clone(&ble) as Arc<dyn BluetoothPrinterClient>,
                releases: releases.source(),
            },
        )
        .await
        .unwrap();
        Self {
            agent,
            fake,
            ipp,
            bluetooth,
            ble,
            releases,
            dir,
            shutdown: watch::channel(false).0,
        }
    }

    pub(crate) fn router(&self) -> axum::Router {
        crate::http::router(
            Arc::clone(self.agent.inner()),
            self.shutdown.subscribe(),
            None,
        )
    }

    pub(crate) fn stop_streams(&self) {
        self.shutdown.send_replace(true);
    }
}

impl Drop for TestAgent {
    fn drop(&mut self) {
        self.fake.unblock_all();
    }
}

/// Polls `condition` until it holds; panics after five seconds.
pub(crate) async fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Runs `future` with a five-second limit.
pub(crate) async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .expect("timed out")
}

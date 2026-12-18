//! Job store and per-printer FIFO workers.
//!
//! Each printer with pending jobs has one worker task that sends its jobs
//! strictly in order; printers never wait for each other. The queued →
//! sending transition and cancellation happen under the same lock, so a
//! canceled job is never sent.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use crate::agent::{Inner, lock};
use crate::bluetooth_printer::BluetoothPrinterClient;
use crate::clock;
use crate::document::{self, HtmlChrome, PreparedDocument};
use crate::encode;
use crate::error::{AgentError, ErrorCode};
use crate::events::Event;
use crate::ids;
use crate::ipp::IppTarget;
use crate::job::{self, JobRecord, JobRequest, JobState, OutputInfo, OutputKind, Source};
use crate::model::{Calibration, Halftone, PrinterProfile};
use crate::net;
use crate::pdf_post;
use crate::peer::{self, AgentTarget, Forward};
use crate::preview;
use crate::printers::{self, IppClient, NetworkProtocol, Target};
use crate::raster::{self, Bitmap, MediaRender, TargetPage};
use crate::render::{HtmlPage, HtmlRenderer};
use crate::system::{Document, DocumentSettings, SpoolerJob, SystemPrinters};

pub(crate) const MAX_QUEUED_PER_PRINTER: usize = 100;
pub(crate) const MAX_RECORDS: usize = 500;
pub(crate) const IDEMPOTENCY_TTL: Duration = Duration::from_secs(24 * 60 * 60);
pub(crate) const MAX_IDEMPOTENCY_KEYS: usize = 10_000;
/// How often a tracked job is polled after its first check.
pub(crate) const TRACK_INTERVAL: Duration = Duration::from_secs(2);
/// Tracking gives up after this long; the job stays `submitted`.
pub(crate) const TRACK_LIMIT: Duration = Duration::from_secs(30 * 60);
/// Tracking gives up after this many state errors in a row.
pub(crate) const MAX_TRACK_ERRORS: u32 = 5;
/// HTML rendering limit handed to the platform renderer.
pub(crate) const HTML_RENDER_TIMEOUT: Duration = Duration::from_secs(60);
/// Kept outputs: the latest jobs that have one.
pub(crate) const MAX_OUTPUTS: usize = 20;
/// Largest kept output, in bytes; bigger outputs are not kept.
pub(crate) const MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;

/// Content waiting in the queue.
#[derive(Debug, Clone)]
enum Payload {
    Bytes(Vec<u8>),
    Document {
        document: Document,
        settings: DocumentSettings,
        halftone: Halftone,
        /// Page a thumbnail is drawn on: the resolved paper.
        target: TargetPage,
    },
    Html {
        html: String,
        page: HtmlPage,
        settings: DocumentSettings,
        halftone: Halftone,
        chrome: Option<HtmlChrome>,
        continuous: bool,
        /// Height the page is rendered taller by before being cropped back.
        pad_mm: f32,
        target: TargetPage,
    },
    /// For a printer of another computer's agent: the request as it came,
    /// forwarded unchanged.
    Forward(Forward),
}

/// What a job sent to its printer: the bytes and their kind.
struct SentOutput {
    kind: OutputKind,
    bytes: Vec<u8>,
}

/// (source principal, idempotency key)
type IdempotencyKey = (String, String);

struct JobEntry {
    /// The record; waiters subscribe to it.
    record: watch::Sender<JobRecord>,
    /// Content waiting to be sent; `None` once sending started or the job
    /// ended.
    payload: Option<Payload>,
}

struct Remembered {
    /// Keeps the latest record even after the job left the store.
    job: watch::Receiver<JobRecord>,
    created: Instant,
}

#[derive(Default)]
pub(crate) struct JobStore {
    entries: HashMap<String, JobEntry>,
    /// Job ids, oldest first.
    order: VecDeque<String>,
    /// Queued job ids per printer. A printer has an entry exactly while its
    /// worker runs.
    queues: HashMap<String, VecDeque<String>>,
    idempotency: HashMap<IdempotencyKey, Remembered>,
    /// Keys in insertion order, for expiry and the size cap.
    idempotency_order: VecDeque<IdempotencyKey>,
    /// Output bytes by job id, for the latest [`MAX_OUTPUTS`] jobs that
    /// have one.
    outputs: HashMap<String, Arc<[u8]>>,
    /// Job ids with a kept output, oldest first.
    output_order: VecDeque<String>,
    /// Page-1 thumbnails by job id.
    thumbnails: HashMap<String, Arc<[u8]>>,
}

impl JobStore {
    fn find_idempotent(&mut self, key: &IdempotencyKey, now: Instant) -> Option<&Remembered> {
        while let Some(oldest) = self.idempotency_order.front() {
            let expired = self
                .idempotency
                .get(oldest)
                .is_none_or(|r| now.duration_since(r.created) >= IDEMPOTENCY_TTL);
            if !expired {
                break;
            }
            if let Some(oldest) = self.idempotency_order.pop_front() {
                self.idempotency.remove(&oldest);
            }
        }
        self.idempotency.get(key)
    }

    fn remember(&mut self, key: IdempotencyKey, job: watch::Receiver<JobRecord>, now: Instant) {
        while self.idempotency_order.len() >= MAX_IDEMPOTENCY_KEYS {
            if let Some(oldest) = self.idempotency_order.pop_front() {
                self.idempotency.remove(&oldest);
            }
        }
        self.idempotency_order.push_back(key.clone());
        self.idempotency
            .insert(key, Remembered { job, created: now });
    }

    /// Drops the oldest finished records beyond [`MAX_RECORDS`]. Unfinished
    /// jobs are never dropped.
    fn evict_records(&mut self) {
        let mut index = 0;
        while self.order.len() > MAX_RECORDS && index < self.order.len() {
            let terminal = self
                .entries
                .get(&self.order[index])
                .is_none_or(|e| e.record.borrow().is_settled());
            if terminal {
                if let Some(id) = self.order.remove(index) {
                    self.entries.remove(&id);
                    self.outputs.remove(&id);
                    self.thumbnails.remove(&id);
                    self.output_order.retain(|queued| *queued != id);
                }
            } else {
                index += 1;
            }
        }
    }

    /// Keeps what a finished job sent and its thumbnail. Returns the info
    /// recorded on the job, whether a thumbnail is kept, and the records
    /// whose output was dropped to stay within [`MAX_OUTPUTS`].
    fn keep_output(
        &mut self,
        id: &str,
        output: Option<SentOutput>,
        thumbnail: Option<Vec<u8>>,
    ) -> (Option<OutputInfo>, bool, Vec<JobRecord>) {
        let mut dropped = Vec::new();
        let thumbnail = match thumbnail {
            Some(bytes) => {
                self.thumbnails.insert(id.to_owned(), Arc::from(bytes));
                true
            }
            None => false,
        };
        let Some(SentOutput { kind, bytes }) =
            output.filter(|out| out.bytes.len() <= MAX_OUTPUT_BYTES)
        else {
            return (None, thumbnail, dropped);
        };
        let info = OutputInfo {
            kind,
            size: bytes.len() as u64,
        };
        while self.output_order.len() >= MAX_OUTPUTS {
            let Some(oldest) = self.output_order.pop_front() else {
                break;
            };
            if self.outputs.remove(&oldest).is_some()
                && let Some(entry) = self.entries.get(&oldest)
            {
                entry.record.send_modify(|record| record.output = None);
                dropped.push(entry.record.borrow().clone());
            }
        }
        self.outputs.insert(id.to_owned(), Arc::from(bytes));
        self.output_order.push_back(id.to_owned());
        (Some(info), thumbnail, dropped)
    }

    fn records(&self) -> impl Iterator<Item = JobRecord> + '_ {
        self.order
            .iter()
            .rev()
            .filter_map(|id| self.entries.get(id))
            .map(|e| e.record.borrow().clone())
    }
}

/// Result of [`Inner::submit_job`].
pub(crate) struct Submitted {
    pub record: JobRecord,
    /// `false` when an idempotent replay returned an existing job.
    pub created: bool,
    pub watch: watch::Receiver<JobRecord>,
}

/// A job taken off a queue for sending.
struct Dispatch {
    id: String,
    printer_name: String,
    document_name: String,
    payload: Payload,
}

/// Where a tracked job is.
pub(crate) enum Tracked {
    /// In an OS spooler, at an IPP printer or (mapped) at another agent.
    Spooler(SpoolerJob),
    /// The outcome can no longer be followed; the job stays `submitted`.
    Untracked,
    /// Ended without printing, with this error.
    Failed(AgentError),
}

/// Reads where a submitted job is (OS spooler, IPP printer or another
/// agent). Blocking.
type JobStatePoll = Arc<dyn Fn() -> Result<Tracked, AgentError> + Send + Sync>;

/// What sending a job produced.
struct DeliveryOutcome {
    system_job_id: Option<u32>,
    pages: Option<u32>,
    /// Present when the job's real outcome can be followed.
    poll: Option<JobStatePoll>,
    /// The bytes sent, kept for inspection when small enough.
    output: Option<SentOutput>,
    /// Page-1 thumbnail (PNG), when the content has pages.
    thumbnail: Option<Vec<u8>>,
}

impl DeliveryOutcome {
    /// Sent to a transport that cannot report the outcome.
    fn untracked(
        pages: Option<u32>,
        output: Option<SentOutput>,
        thumbnail: Option<Vec<u8>>,
    ) -> Self {
        Self {
            system_job_id: None,
            pages,
            poll: None,
            output,
            thumbnail,
        }
    }
}

fn update(record: &mut JobRecord, state: JobState, error: Option<AgentError>) {
    record.state = state;
    record.error = error;
    record.updated_at = clock::now();
}

fn job_not_found(id: &str) -> AgentError {
    AgentError::new(ErrorCode::JobNotFound, format!("no job with id {id:?}"))
}

impl Inner {
    /// Validates, encodes and enqueues a job, or returns the existing job
    /// for a repeated idempotency key.
    pub(crate) fn submit_job(
        self: &Arc<Self>,
        request: JobRequest,
        source: Source,
    ) -> Result<Submitted, AgentError> {
        let request = job::validate(request)?;
        let idempotency_key = request
            .idempotency_key
            .clone()
            .map(|key| (source.principal_key(), key));
        let replay = |store: &mut JobStore, key: &IdempotencyKey| {
            store
                .find_idempotent(key, Instant::now())
                .map(|remembered| Submitted {
                    record: remembered.job.borrow().clone(),
                    created: false,
                    watch: remembered.job.clone(),
                })
        };
        if let Some(key) = &idempotency_key
            && let Some(existing) = replay(&mut lock(&self.jobs), key)
        {
            return Ok(existing);
        }

        let printer = self.resolve_printer(request.printer.as_deref())?;
        let content_type = request.content.content_type();
        let is_document = request.content.is_document();
        // Encoding and document validation errors surface synchronously; no
        // job is created. Agent printers leave both to the other agent.
        let payload = if printer.protocol == Some(NetworkProtocol::Agent) {
            Payload::Forward(Forward {
                content: request.content,
                copies: request.copies,
                options: request.options,
            })
        } else if is_document {
            if matches!(
                printer.protocol,
                Some(NetworkProtocol::Raw | NetworkProtocol::Bluetooth)
            ) && let Some(err) = printers::raw_document_error(&printer.profile)
            {
                return Err(err);
            }
            let capabilities = self.capabilities(&printer.id)?;
            if !capabilities.documents {
                return Err(AgentError::new(
                    ErrorCode::DocumentsNotSupported,
                    format!("{} does not accept document jobs", printer.name),
                ));
            }
            // RAW printers rasterize the HTML at the profile's resolution;
            // barcodes snap their modules to those dots.
            let raster_dpi = matches!(
                printer.protocol,
                Some(NetworkProtocol::Raw | NetworkProtocol::Bluetooth)
            )
            .then_some(printer.profile.dpi);
            match document::prepare(
                request.content,
                request.options,
                &capabilities,
                request.copies,
                raster_dpi,
            )? {
                PreparedDocument::Document {
                    document,
                    settings,
                    halftone,
                } => Payload::Document {
                    target: document::preview_page(&settings, &capabilities),
                    document,
                    settings,
                    halftone,
                },
                PreparedDocument::Html { .. } if self.html.is_none() => {
                    return Err(document::html_unavailable());
                }
                PreparedDocument::Html {
                    html,
                    page,
                    settings,
                    halftone,
                    chrome,
                    continuous,
                    pad_mm,
                } => Payload::Html {
                    target: document::preview_page(&settings, &capabilities),
                    html,
                    page,
                    settings,
                    halftone,
                    chrome,
                    continuous,
                    pad_mm,
                },
            }
        } else {
            Payload::Bytes(job::encode_content(
                &request.content,
                request.copies,
                &printer.profile,
            )?)
        };
        let now = clock::now();
        let record = JobRecord {
            id: ids::job_id()?,
            printer: printer.id.clone(),
            printer_name: printer.name.clone(),
            content_type,
            document_name: request.document_name,
            copies: request.copies,
            state: JobState::Queued,
            error: None,
            system_job_id: None,
            pages: None,
            tracking: false,
            spooler: None,
            thumbnail: false,
            output: None,
            source,
            created_at: now.clone(),
            updated_at: now,
        };

        let mut store = lock(&self.jobs);
        // A concurrent request with the same key may have won the race.
        if let Some(key) = &idempotency_key
            && let Some(existing) = replay(&mut store, key)
        {
            return Ok(existing);
        }
        let queued = store.queues.get(&printer.id).map_or(0, VecDeque::len);
        if queued >= MAX_QUEUED_PER_PRINTER {
            return Err(AgentError::new(
                ErrorCode::QueueFull,
                format!("{MAX_QUEUED_PER_PRINTER} jobs are already waiting for this printer"),
            ));
        }
        let (sender, watch) = watch::channel(record.clone());
        let id = record.id.clone();
        store.entries.insert(
            id.clone(),
            JobEntry {
                record: sender,
                payload: Some(payload),
            },
        );
        store.order.push_back(id.clone());
        if let Some(key) = idempotency_key {
            store.remember(key, watch.clone(), Instant::now());
        }
        let start_worker = match store.queues.entry(printer.id.clone()) {
            Entry::Occupied(mut queue) => {
                queue.get_mut().push_back(id.clone());
                false
            }
            Entry::Vacant(slot) => {
                slot.insert(VecDeque::from([id.clone()]));
                true
            }
        };
        store.evict_records();
        self.emit(Event::Job {
            job: record.clone(),
        });
        drop(store);

        tracing::info!(job = %id, printer = %printer.name, "job queued");
        if start_worker {
            let inner = Arc::clone(self);
            self.runtime
                .spawn(async move { inner.run_worker(printer.id).await });
        }
        Ok(Submitted {
            record,
            created: true,
            watch,
        })
    }

    async fn run_worker(self: &Arc<Self>, printer_id: String) {
        while let Some(dispatch) = self.next_job(&printer_id) {
            let Dispatch {
                id,
                printer_name,
                document_name,
                payload,
            } = dispatch;
            let result = self.deliver(&printer_id, &id, document_name, payload).await;
            match &result {
                Ok(outcome) => tracing::info!(
                    job = %id,
                    printer = %printer_name,
                    system_job_id = ?outcome.system_job_id,
                    pages = ?outcome.pages,
                    "job submitted"
                ),
                Err(err) => tracing::warn!(
                    job = %id,
                    printer = %printer_name,
                    code = ?err.code,
                    error = %err.message,
                    "job failed"
                ),
            }
            self.finish_job(&id, printer_name, result);
        }
    }

    /// Pops the next queued job and marks it `sending`, or ends the worker
    /// (removing the queue) when none is left.
    fn next_job(&self, printer_id: &str) -> Option<Dispatch> {
        let mut guard = lock(&self.jobs);
        let store = &mut *guard;
        loop {
            let Some(id) = store.queues.get_mut(printer_id)?.pop_front() else {
                store.queues.remove(printer_id);
                return None;
            };
            let Some(entry) = store.entries.get_mut(&id) else {
                continue;
            };
            if entry.record.borrow().state != JobState::Queued {
                continue;
            }
            let Some(payload) = entry.payload.take() else {
                continue;
            };
            entry
                .record
                .send_modify(|r| update(r, JobState::Sending, None));
            let record = entry.record.borrow().clone();
            self.emit(Event::Job {
                job: record.clone(),
            });
            return Some(Dispatch {
                id,
                printer_name: record.printer_name,
                document_name: record.document_name,
                payload,
            });
        }
    }

    /// Hands the content to the transport on a blocking thread.
    async fn deliver(
        &self,
        printer_id: &str,
        job_id: &str,
        document_name: String,
        payload: Payload,
    ) -> Result<DeliveryOutcome, AgentError> {
        let target = self.printer_target(printer_id).ok_or_else(|| {
            AgentError::new(
                ErrorCode::PrinterNotFound,
                "the printer was removed before the job was sent",
            )
        })?;
        // The printer's calibration, as it is when the job is sent.
        let calibration = self
            .resolve_printer(Some(printer_id))
            .map(|printer| printer.profile.calibration)
            .unwrap_or_default();
        let system = Arc::clone(&self.system);
        let ipp = Arc::clone(&self.ipp);
        let ble = Arc::clone(&self.ble);
        let html = self.html.clone();
        let job_id = job_id.to_owned();
        // The payload moves to the blocking thread and is freed after sending.
        tokio::task::spawn_blocking(move || match target {
            Target::Agent(target) => send_to_agent(target, &job_id, &document_name, payload),
            Target::System { name } => send_to_system(
                system,
                html.as_deref(),
                name,
                &document_name,
                payload,
                &calibration,
            ),
            Target::Raw {
                host,
                port,
                profile,
            } => send_to_raw(html.as_deref(), &host, port, &profile, payload),
            Target::Ipp(target) => send_to_ipp(
                ipp,
                html.as_deref(),
                target,
                &document_name,
                payload,
                &calibration,
            ),
            Target::Bluetooth {
                device_id,
                service_uuid,
                characteristic_uuid,
                profile,
            } => send_to_bluetooth(
                ble,
                html.as_deref(),
                &device_id,
                &service_uuid,
                &characteristic_uuid,
                &profile,
                payload,
            ),
        })
        .await
        .map_err(|err| AgentError::new(ErrorCode::Internal, format!("print task failed: {err}")))?
    }

    fn finish_job(
        self: &Arc<Self>,
        id: &str,
        printer_name: String,
        result: Result<DeliveryOutcome, AgentError>,
    ) {
        let mut poll = None;
        let mut dropped: Vec<JobRecord> = Vec::new();
        let updated;
        {
            let mut store = lock(&self.jobs);
            let outcome = match result {
                Ok(outcome) => {
                    let (output, thumbnail, records) =
                        store.keep_output(id, outcome.output, outcome.thumbnail);
                    dropped = records;
                    Ok((
                        outcome.system_job_id,
                        outcome.pages,
                        outcome.poll,
                        output,
                        thumbnail,
                    ))
                }
                Err(err) => Err(err),
            };
            let Some(entry) = store.entries.get(id) else {
                return;
            };
            entry.record.send_modify(|r| match outcome {
                Ok((system_job_id, pages, outcome_poll, output, thumbnail)) => {
                    r.system_job_id = system_job_id;
                    if let Some(pages) = pages {
                        r.pages = Some(pages);
                    }
                    r.tracking = outcome_poll.is_some();
                    r.spooler = None;
                    r.thumbnail = thumbnail;
                    r.output = output;
                    update(r, JobState::Submitted, None);
                    poll = outcome_poll;
                }
                Err(err) => {
                    r.tracking = false;
                    r.spooler = None;
                    update(r, JobState::Failed, Some(err));
                }
            });
            updated = entry.record.borrow().clone();
        }
        for job in dropped {
            self.emit(Event::Job { job });
        }
        self.emit(Event::Job { job: updated });
        if let Some(poll) = poll {
            let inner = Arc::clone(self);
            let id = id.to_owned();
            self.runtime.spawn(async move {
                inner.track_job(id, printer_name, poll).await;
            });
        }
    }

    /// Polls the job (OS spooler or IPP printer) until it printed, failed
    /// or disappeared: at once, then every [`TRACK_INTERVAL`]. Gives up
    /// after [`TRACK_LIMIT`] or [`MAX_TRACK_ERRORS`] failed reads in a row;
    /// the job then stays `submitted` without tracking.
    async fn track_job(self: Arc<Self>, id: String, printer_name: String, poll: JobStatePoll) {
        let started = Instant::now();
        let mut deleting = false;
        let mut errors = 0;
        let mut first = true;
        loop {
            if !first {
                tokio::time::sleep(TRACK_INTERVAL).await;
            }
            first = false;
            let Some(record) = self.job(&id) else {
                return;
            };
            if record.state != JobState::Submitted || !record.tracking {
                return;
            }
            if started.elapsed() >= TRACK_LIMIT {
                tracing::info!(job = %id, printer = %printer_name, "stopped tracking the job: time limit");
                self.stop_tracking(&id);
                return;
            }
            let poll = Arc::clone(&poll);
            let tracked = match tokio::task::spawn_blocking(move || poll()).await {
                Ok(Ok(tracked)) => {
                    errors = 0;
                    tracked
                }
                Ok(Err(err)) => {
                    errors += 1;
                    tracing::warn!(
                        job = %id,
                        printer = %printer_name,
                        code = ?err.code,
                        error = %err.message,
                        errors,
                        "cannot read the job state"
                    );
                    if errors >= MAX_TRACK_ERRORS {
                        self.stop_tracking(&id);
                        return;
                    }
                    continue;
                }
                Err(err) => {
                    errors += 1;
                    tracing::error!(job = %id, error = %err, errors, "job state task failed");
                    if errors >= MAX_TRACK_ERRORS {
                        self.stop_tracking(&id);
                        return;
                    }
                    continue;
                }
            };
            let spooler = match tracked {
                Tracked::Spooler(spooler) => spooler,
                Tracked::Untracked => {
                    tracing::info!(job = %id, printer = %printer_name, "stopped tracking the job: outcome unknown");
                    self.stop_tracking(&id);
                    return;
                }
                Tracked::Failed(error) => {
                    self.update_tracked(&id, |record| {
                        record.tracking = false;
                        record.spooler = None;
                        update(record, JobState::Failed, Some(error));
                    });
                    return;
                }
            };
            match spooler {
                SpoolerJob::Ended { canceled, message } => {
                    let code = if canceled {
                        ErrorCode::JobDeleted
                    } else {
                        ErrorCode::PrinterError
                    };
                    let error = AgentError::new(code, message);
                    self.update_tracked(&id, |record| {
                        record.tracking = false;
                        record.spooler = None;
                        update(record, JobState::Failed, Some(error));
                    });
                    return;
                }
                SpoolerJob::Present {
                    status,
                    printed,
                    deleting: is_deleting,
                } => {
                    if printed {
                        self.update_tracked(&id, |record| {
                            record.tracking = false;
                            record.spooler = None;
                            update(record, JobState::Printed, None);
                        });
                        return;
                    }
                    deleting |= is_deleting;
                    self.update_tracked(&id, |record| {
                        record.spooler = Some(status);
                    });
                }
                SpoolerJob::Gone => {
                    if deleting {
                        let error = AgentError::new(
                            ErrorCode::JobDeleted,
                            "the job left the spooler without printing",
                        );
                        self.update_tracked(&id, |record| {
                            record.tracking = false;
                            record.spooler = None;
                            update(record, JobState::Failed, Some(error));
                        });
                    } else {
                        self.update_tracked(&id, |record| {
                            record.tracking = false;
                            record.spooler = None;
                            update(record, JobState::Printed, None);
                        });
                    }
                    return;
                }
            }
        }
    }

    /// Ends tracking without an outcome; the job stays `submitted`.
    fn stop_tracking(&self, id: &str) {
        self.update_tracked(id, |record| {
            record.tracking = false;
            record.spooler = None;
            record.updated_at = clock::now();
        });
    }

    /// Applies `change` to a tracked job and emits an event when it differs.
    fn update_tracked(&self, id: &str, change: impl FnOnce(&mut JobRecord)) {
        let event = {
            let store = lock(&self.jobs);
            let Some(entry) = store.entries.get(id) else {
                return;
            };
            if entry.record.borrow().state != JobState::Submitted || !entry.record.borrow().tracking
            {
                return;
            }
            let before = entry.record.borrow().clone();
            entry.record.send_modify(change);
            let after = entry.record.borrow().clone();
            if after == before {
                return;
            }
            after
        };
        self.emit(Event::Job { job: event });
    }

    /// Ends a job that is still queued with `state` (canceled or expired).
    ///
    /// Errors: `job_not_found`, `job_not_cancelable` once sending started.
    pub(crate) fn abort_queued(
        &self,
        id: &str,
        state: JobState,
        error: Option<AgentError>,
    ) -> Result<JobRecord, AgentError> {
        let mut guard = lock(&self.jobs);
        let store = &mut *guard;
        let entry = store.entries.get_mut(id).ok_or_else(|| job_not_found(id))?;
        if entry.record.borrow().state != JobState::Queued {
            return Err(AgentError::new(
                ErrorCode::JobNotCancelable,
                "the job is already being sent or has finished",
            ));
        }
        entry.payload = None;
        entry.record.send_modify(|r| update(r, state, error));
        let record = entry.record.borrow().clone();
        if let Some(queue) = store.queues.get_mut(&record.printer) {
            queue.retain(|queued| queued != id);
        }
        self.emit(Event::Job {
            job: record.clone(),
        });
        tracing::info!(job = %id, state = ?state, "job ended before sending");
        Ok(record)
    }

    pub(crate) fn cancel_job(&self, id: &str) -> Result<JobRecord, AgentError> {
        let error = AgentError::new(ErrorCode::JobCanceled, "the job was canceled");
        self.abort_queued(id, JobState::Canceled, Some(error))
    }

    pub(crate) fn job(&self, id: &str) -> Option<JobRecord> {
        lock(&self.jobs)
            .entries
            .get(id)
            .map(|e| e.record.borrow().clone())
    }

    /// Newest first; only `source`'s jobs when given.
    pub(crate) fn job_list(&self, source: Option<&Source>) -> Vec<JobRecord> {
        let store = lock(&self.jobs);
        store
            .records()
            .filter(|r| source.is_none_or(|s| r.source.same_principal(s)))
            .collect()
    }

    /// Page-1 thumbnail (PNG) of a job, visible like [`Self::job`]. Errors:
    /// `job_not_found` (also for another source's job), `output_unavailable`
    /// when none is kept.
    pub(crate) fn job_thumbnail(
        &self,
        id: &str,
        source: Option<&Source>,
    ) -> Result<Arc<[u8]>, AgentError> {
        let store = lock(&self.jobs);
        let visible = store.entries.get(id).is_some_and(|entry| {
            let record = entry.record.borrow();
            source.is_none_or(|s| record.source.same_principal(s))
        });
        if !visible {
            return Err(job_not_found(id));
        }
        store
            .thumbnails
            .get(id)
            .cloned()
            .ok_or_else(|| output_unavailable("the job has no thumbnail"))
    }

    /// What the job sent to its printer and the bytes, visible like
    /// [`Self::job`]. Errors: `job_not_found` (also for another source's
    /// job), `output_unavailable` when none is kept.
    pub(crate) fn job_output(
        &self,
        id: &str,
        source: Option<&Source>,
    ) -> Result<(OutputInfo, Arc<[u8]>), AgentError> {
        let store = lock(&self.jobs);
        let Some(entry) = store.entries.get(id) else {
            return Err(job_not_found(id));
        };
        let info = {
            let record = entry.record.borrow();
            if source.is_some_and(|s| !record.source.same_principal(s)) {
                return Err(job_not_found(id));
            }
            record.output
        };
        let info = info.ok_or_else(|| output_unavailable("the job output is not kept"))?;
        let bytes = store
            .outputs
            .get(id)
            .cloned()
            .ok_or_else(|| output_unavailable("the job output is not kept"))?;
        Ok((info, bytes))
    }
}

fn output_unavailable(message: &str) -> AgentError {
    AgentError::new(ErrorCode::OutputUnavailable, message)
}

/// A payload ready for a transport: HTML is rendered to PDF, with the
/// header and footer composed in and continuous pages cropped.
enum Content {
    Bytes(Vec<u8>),
    Document {
        document: Document,
        settings: DocumentSettings,
        halftone: Halftone,
        /// Page a thumbnail is drawn on.
        target: TargetPage,
    },
}

fn into_content(html: Option<&dyn HtmlRenderer>, payload: Payload) -> Result<Content, AgentError> {
    Ok(match payload {
        Payload::Bytes(bytes) => Content::Bytes(bytes),
        Payload::Document {
            document,
            settings,
            halftone,
            target,
        } => Content::Document {
            document,
            settings,
            halftone,
            target,
        },
        Payload::Html {
            html: source,
            page,
            settings,
            halftone,
            chrome,
            continuous,
            pad_mm,
            target,
        } => {
            let pdf =
                document::render_html(html, &source, page, chrome.as_ref(), continuous, pad_mm)?;
            Content::Document {
                document: Document::Pdf(pdf),
                settings,
                halftone,
                target,
            }
        }
        Payload::Forward(_) => return Err(not_forwardable()),
    })
}

/// A forwarded job met a printer that is not another agent's, or the
/// reverse; protocol changes between the two are refused, so this means a
/// bug.
fn not_forwardable() -> AgentError {
    AgentError::new(
        ErrorCode::Internal,
        "the job and its printer disagree about forwarding",
    )
}

/// Another computer's agent: the request goes there unchanged (that agent
/// renders, encodes and calibrates it) and the job there is followed.
fn send_to_agent(
    target: AgentTarget,
    job_id: &str,
    document_name: &str,
    payload: Payload,
) -> Result<DeliveryOutcome, AgentError> {
    let Payload::Forward(forward) = payload else {
        return Err(not_forwardable());
    };
    let remote_job = peer::submit(&target, job_id, document_name, &forward)?;
    drop(forward);
    Ok(DeliveryOutcome {
        system_job_id: None,
        pages: None,
        poll: Some(Arc::new(move || peer::progress(&target, &remote_job))),
        output: None,
        thumbnail: None,
    })
}

/// Applies the printer's calibration to a document a PDF printer receives:
/// PDFs get a content transform, images become a one-page PDF first. Only
/// calibrations that move content change anything.
fn calibrate_document(
    document: Document,
    calibration: &Calibration,
) -> Result<Document, AgentError> {
    if !calibration.moves_content() {
        return Ok(document);
    }
    match document {
        Document::Pdf(bytes) => Ok(Document::Pdf(pdf_post::calibrate_pdf(&bytes, calibration)?)),
        Document::Image(bytes) => Ok(Document::Pdf(pdf_post::image_to_pdf(&bytes, calibration)?)),
    }
}

/// The bytes sent and their kind, for keeping.
fn sent_output(document: Document) -> SentOutput {
    match document {
        Document::Pdf(bytes) => SentOutput {
            kind: OutputKind::Pdf,
            bytes,
        },
        Document::Image(bytes) => SentOutput {
            kind: OutputKind::Image,
            bytes,
        },
    }
}

/// Page-1 thumbnail of `document`; a failure only loses the thumbnail.
fn thumbnail_of(
    document: &Document,
    target: &TargetPage,
    settings: &DocumentSettings,
) -> Option<Vec<u8>> {
    match preview::thumbnail_of_document(document, target, settings) {
        Ok(png) => Some(png),
        Err(err) => {
            tracing::debug!(
                code = ?err.code,
                error = %err.message,
                "no thumbnail for the job"
            );
            None
        }
    }
}

/// Reads the printer's status first: the spooler would accept a job for an
/// offline printer and print it later, after the client was told it failed.
fn send_to_system(
    system: Arc<dyn SystemPrinters>,
    html: Option<&dyn HtmlRenderer>,
    name: String,
    document_name: &str,
    payload: Payload,
    calibration: &Calibration,
) -> Result<DeliveryOutcome, AgentError> {
    let listed = system.list()?;
    let printer = listed.iter().find(|p| p.name == name).ok_or_else(|| {
        AgentError::new(
            ErrorCode::PrinterNotFound,
            "the printer is no longer installed",
        )
    })?;
    if let Some(err) = printers::readiness_error(&printer.status) {
        return Err(err);
    }
    let (system_job_id, pages, output, thumbnail) = match into_content(html, payload)? {
        Content::Bytes(bytes) => {
            let job_id = system.send_raw(&name, document_name, &bytes)?;
            (
                job_id,
                None,
                Some(SentOutput {
                    kind: OutputKind::Commands,
                    bytes,
                }),
                None,
            )
        }
        // Drivers handle grays themselves; the halftone does not apply.
        Content::Document {
            document,
            settings,
            target,
            ..
        } => {
            let document = calibrate_document(document, calibration)?;
            let outcome = system.print_document(&name, document_name, &document, &settings)?;
            let thumbnail = thumbnail_of(&document, &target, &settings);
            (
                outcome.job_id,
                outcome.pages,
                Some(sent_output(document)),
                thumbnail,
            )
        }
    };
    let poll = system_job_id.map(|job_id| -> JobStatePoll {
        Arc::new(move || system.job_state(&name, job_id).map(Tracked::Spooler))
    });
    Ok(DeliveryOutcome {
        system_job_id,
        pages,
        poll,
        output,
        thumbnail,
    })
}

/// Sends to a BLE GATT printer through its selected characteristic. The
/// output is byte-for-byte the same command stream as a RAW printer.
fn send_to_bluetooth(
    ble: Arc<dyn BluetoothPrinterClient>,
    html: Option<&dyn HtmlRenderer>,
    device_id: &str,
    service_uuid: &str,
    characteristic_uuid: &str,
    profile: &PrinterProfile,
    payload: Payload,
) -> Result<DeliveryOutcome, AgentError> {
    match into_content(html, payload)? {
        Content::Bytes(bytes) => {
            ble.send(device_id, service_uuid, characteristic_uuid, &bytes)?;
            Ok(DeliveryOutcome::untracked(
                None,
                Some(SentOutput {
                    kind: OutputKind::Commands,
                    bytes,
                }),
                None,
            ))
        }
        Content::Document {
            document,
            settings,
            halftone,
            ..
        } => {
            let (bytes, pages, first) =
                document_to_commands(&document, profile, &settings, halftone)?;
            drop(document);
            job::check_size(bytes.len())?;
            ble.send(device_id, service_uuid, characteristic_uuid, &bytes)?;
            let thumbnail = first.as_ref().and_then(|bitmap| {
                preview::thumbnail_of_bitmap(bitmap)
                    .map_err(|err| {
                        tracing::debug!(
                            code = ?err.code,
                            error = %err.message,
                            "no thumbnail for the job"
                        );
                    })
                    .ok()
            });
            Ok(DeliveryOutcome::untracked(
                Some(pages),
                Some(SentOutput {
                    kind: OutputKind::Commands,
                    bytes,
                }),
                thumbnail,
            ))
        }
    }
}

/// RAW TCP: documents are rasterized for the profile's media and encoded in
/// its command language. The printer cannot report the outcome.
fn send_to_raw(
    html: Option<&dyn HtmlRenderer>,
    host: &str,
    port: u16,
    profile: &PrinterProfile,
    payload: Payload,
) -> Result<DeliveryOutcome, AgentError> {
    match into_content(html, payload)? {
        Content::Bytes(bytes) => {
            net::send(host, port, &bytes)?;
            Ok(DeliveryOutcome::untracked(
                None,
                Some(SentOutput {
                    kind: OutputKind::Commands,
                    bytes,
                }),
                None,
            ))
        }
        Content::Document {
            document,
            settings,
            halftone,
            ..
        } => {
            let (bytes, pages, first) =
                document_to_commands(&document, profile, &settings, halftone)?;
            drop(document);
            job::check_size(bytes.len())?;
            net::send(host, port, &bytes)?;
            let thumbnail = first.as_ref().and_then(|bitmap| {
                preview::thumbnail_of_bitmap(bitmap)
                    .map_err(|err| {
                        tracing::debug!(
                            code = ?err.code,
                            error = %err.message,
                            "no thumbnail for the job"
                        );
                    })
                    .ok()
            });
            Ok(DeliveryOutcome::untracked(
                Some(pages),
                Some(SentOutput {
                    kind: OutputKind::Commands,
                    bytes,
                }),
                thumbnail,
            ))
        }
    }
}

/// Encodes a document for a command-language printer: the 1-bit pages are
/// placed on the profile's media with the calibration, and page 1 is also
/// returned for the thumbnail.
fn document_to_commands(
    document: &Document,
    profile: &PrinterProfile,
    settings: &DocumentSettings,
    halftone: Halftone,
) -> Result<(Vec<u8>, u32, Option<Bitmap>), AgentError> {
    let media = profile.media.as_ref().ok_or_else(|| {
        AgentError::new(
            ErrorCode::MediaRequired,
            "set the loaded label or receipt size in the printer profile to print documents",
        )
    })?;
    let mut job = encode::BitmapJob::new(
        profile.language,
        profile.dpi,
        media,
        &profile.calibration,
        settings.copies,
    )?;
    let render = MediaRender {
        orientation: settings.orientation,
        scale: settings.scale,
        pages: settings.pages.as_deref(),
        halftone,
        calibrate: true,
    };
    let mut first = None;
    let pages = raster::media_bitmaps(document, profile, &render, &mut |bitmap| {
        if first.is_none() {
            first = Some(bitmap.clone());
        }
        job.page(&bitmap)
    })?;
    Ok((job.finish(), pages, first))
}

/// IPP: documents go to the printer as PDF, JPEG or PWG raster (the client
/// picks), bytes as `application/octet-stream`; the job is then tracked.
fn send_to_ipp(
    ipp: Arc<dyn IppClient>,
    html: Option<&dyn HtmlRenderer>,
    target: IppTarget,
    document_name: &str,
    payload: Payload,
    calibration: &Calibration,
) -> Result<DeliveryOutcome, AgentError> {
    let (job_id, pages, output, thumbnail) = match into_content(html, payload)? {
        Content::Bytes(bytes) => {
            let job_id = ipp.print_raw(&target, document_name, &bytes)?;
            (
                job_id,
                None,
                Some(SentOutput {
                    kind: OutputKind::Commands,
                    bytes,
                }),
                None,
            )
        }
        // The printer handles grays itself; the halftone does not apply.
        Content::Document {
            document,
            settings,
            target: page,
            ..
        } => {
            let document = calibrate_document(document, calibration)?;
            let (job_id, pages) =
                ipp.print_document(&target, document_name, &document, &settings)?;
            let thumbnail = thumbnail_of(&document, &page, &settings);
            (job_id, pages, Some(sent_output(document)), thumbnail)
        }
    };
    Ok(DeliveryOutcome {
        system_job_id: Some(job_id),
        pages,
        poll: Some(Arc::new(move || {
            ipp.job_state(&target, job_id).map(Tracked::Spooler)
        })),
        output,
        thumbnail,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::{Ipv4Addr, TcpListener};

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    use super::*;
    use crate::agent::lock;
    use crate::job::JobContent;
    use crate::model::{
        ColorMode, CommandLanguage, Duplex, Media, Orientation, PaperSize, PrintOptions,
        PrinterState, Scale, SpoolerJobStatus, StatusDetail,
    };
    use crate::printers::{
        BluetoothGattCharacteristic, BluetoothGattService, BluetoothPrinter, NewBluetoothPrinter,
        NewNetworkPrinter, Printer, PrinterUpdate,
    };
    use crate::system::PaperChoice;
    use crate::testing::{FakeSystem, IppSent, TestAgent, eventually};

    const A: &str = "Printer A";
    const B: &str = "Printer B";

    fn raw(bytes: &[u8]) -> JobRequest {
        JobRequest {
            printer: None,
            content: JobContent::Raw {
                data: STANDARD.encode(bytes),
            },
            copies: None,
            idempotency_key: None,
            document_name: None,
            options: None,
        }
    }

    fn to(printer: &str, bytes: &[u8]) -> JobRequest {
        JobRequest {
            printer: Some(ids::system_printer_id(printer)),
            ..raw(bytes)
        }
    }

    fn device(id: &str) -> Source {
        Source::Device {
            device_id: id.to_owned(),
            device_name: "Phone".to_owned(),
        }
    }

    async fn wait_state(t: &TestAgent, id: &str, state: JobState) -> JobRecord {
        let inner = t.agent.inner();
        eventually(&format!("job {id} to be {state:?}"), || {
            inner.job(id).is_some_and(|r| r.state == state)
        })
        .await;
        inner.job(id).unwrap()
    }

    const BT_SERVICE: &str = "0000ffe0-0000-1000-8000-00805f9b34fb";
    const BT_CHARACTERISTIC: &str = "0000ffe1-0000-1000-8000-00805f9b34fb";

    fn bluetooth_request() -> NewBluetoothPrinter {
        NewBluetoothPrinter {
            name: "Label BT".to_owned(),
            device_id: "AA:BB:CC:DD:EE:FF".to_owned(),
            service_uuid: BT_SERVICE.to_owned(),
            characteristic_uuid: BT_CHARACTERISTIC.to_owned(),
            profile: None,
        }
    }

    #[tokio::test]
    async fn bluetooth_printers_use_the_selected_gatt_characteristic() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        t.ble.devices(vec![BluetoothPrinter {
            device_id: "AA:BB:CC:DD:EE:FF".to_owned(),
            name: "Label BT".to_owned(),
        }]);
        t.ble.services(
            "AA:BB:CC:DD:EE:FF",
            vec![BluetoothGattService {
                uuid: BT_SERVICE.to_owned(),
                characteristics: vec![BluetoothGattCharacteristic {
                    uuid: BT_CHARACTERISTIC.to_owned(),
                    write: true,
                }],
            }],
        );
        let found = t
            .agent
            .discover_bluetooth_printers(Duration::from_secs(4))
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Label BT");
        let gatt = t.agent.bluetooth_gatt("AA:BB:CC:DD:EE:FF").await.unwrap();
        assert_eq!(gatt[0].uuid, BT_SERVICE);
        assert!(gatt[0].characteristics[0].write);
        assert_eq!(
            t.agent
                .discover_bluetooth_printers(Duration::from_secs(0))
                .await
                .unwrap_err()
                .code,
            ErrorCode::BadRequest
        );

        let printer = t
            .agent
            .add_bluetooth_printer(bluetooth_request())
            .await
            .unwrap();
        assert_eq!(printer.kind, printers::PrinterKind::Network);
        assert_eq!(printer.protocol, Some(NetworkProtocol::Bluetooth));
        assert_eq!(printer.address.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(
            t.agent
                .add_bluetooth_printer(bluetooth_request())
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidPrinterConfig
        );
        let mut bad = bluetooth_request();
        bad.service_uuid = "not-a-uuid".to_owned();
        assert_eq!(
            t.agent.add_bluetooth_printer(bad).await.unwrap_err().code,
            ErrorCode::InvalidPrinterConfig
        );

        let request = JobRequest {
            printer: Some(printer.id.clone()),
            ..raw(b"SIZE 60 mm,40 mm\r\nPRINT 1,1\r\n")
        };
        let record = t.agent.submit(request, Source::Local).unwrap();
        let done = wait_state(&t, &record.id, JobState::Submitted).await;
        assert_eq!(done.pages, None);
        let sent = t.ble.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "AA:BB:CC:DD:EE:FF");
        assert_eq!(sent[0].1, BT_SERVICE);
        assert_eq!(sent[0].2, BT_CHARACTERISTIC);
        assert_eq!(sent[0].3, b"SIZE 60 mm,40 mm\r\nPRINT 1,1\r\n");

        t.agent.remove_printer(&printer.id).unwrap();
        assert!(t.agent.printers().is_empty());
    }

    #[tokio::test]
    async fn a_failed_bluetooth_probe_is_not_saved() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        t.ble.fail_with(Some(AgentError::new(
            ErrorCode::ConnectFailed,
            "unreachable",
        )));
        assert_eq!(
            t.agent
                .add_bluetooth_printer(bluetooth_request())
                .await
                .unwrap_err()
                .code,
            ErrorCode::ConnectFailed
        );
        assert!(t.agent.printers().is_empty());
    }

    #[tokio::test]
    async fn sends_to_default_printer_and_reports_submitted() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let mut request = raw(b"SIZE 60 mm,40 mm\r\n");
        request.copies = Some(2);
        request.document_name = Some("Waybill SF123".to_owned());
        let record = t.agent.submit(request, Source::Local).unwrap();
        assert_eq!(record.state, JobState::Queued);
        assert_eq!(record.printer, ids::system_printer_id(A));
        let done = wait_state(&t, &record.id, JobState::Printed).await;
        assert_eq!(done.system_job_id, Some(1));
        assert!(!done.tracking);
        let sent = t.fake.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].printer, A);
        assert_eq!(sent[0].document, "Waybill SF123");
        assert_eq!(sent[0].data, b"SIZE 60 mm,40 mm\r\nSIZE 60 mm,40 mm\r\n");
    }

    #[tokio::test]
    async fn text_uses_the_profile_encoding() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let request = JobRequest {
            content: JobContent::Text {
                text: "中文".to_owned(),
                encoding: None,
            },
            ..raw(b"")
        };
        let record = t.agent.submit(request, Source::Local).unwrap();
        wait_state(&t, &record.id, JobState::Printed).await;
        // GBK, not UTF-8.
        assert_eq!(t.fake.sent()[0].data, [0xd6, 0xd0, 0xce, 0xc4]);
    }

    #[tokio::test]
    async fn encoding_errors_create_no_job() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let request = JobRequest {
            content: JobContent::Text {
                text: "😀".to_owned(),
                encoding: Some("gbk".to_owned()),
            },
            ..raw(b"")
        };
        let err = t.agent.submit(request, Source::Local).unwrap_err();
        assert_eq!(err.code, ErrorCode::UnencodableText);
        assert!(t.agent.jobs().is_empty());
    }

    #[tokio::test]
    async fn unknown_or_missing_printer_is_printer_not_found() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        let err = t.agent.submit(raw(b"x"), Source::Local).unwrap_err();
        assert_eq!(err.code, ErrorCode::PrinterNotFound);
        let err = t.agent.submit(to(A, b"x"), Source::Local).unwrap_err();
        assert_eq!(err.code, ErrorCode::PrinterNotFound);
    }

    #[tokio::test]
    async fn canceled_job_is_never_sent() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        t.fake.block(A);
        let first = t.agent.submit(raw(b"first"), Source::Local).unwrap();
        eventually("first job to reach the spooler", || t.fake.is_sending(A)).await;
        let second = t.agent.submit(raw(b"second"), Source::Local).unwrap();

        let canceled = t.agent.cancel_job(&second.id).unwrap();
        assert_eq!(canceled.state, JobState::Canceled);
        assert_eq!(canceled.error.unwrap().code, ErrorCode::JobCanceled);
        // Sending jobs cannot be canceled.
        let err = t.agent.cancel_job(&first.id).unwrap_err();
        assert_eq!(err.code, ErrorCode::JobNotCancelable);
        assert_eq!(
            t.agent.cancel_job(&second.id).unwrap_err().code,
            ErrorCode::JobNotCancelable
        );
        assert_eq!(
            t.agent.cancel_job("job_missing").unwrap_err().code,
            ErrorCode::JobNotFound
        );

        t.fake.unblock_all();
        wait_state(&t, &first.id, JobState::Printed).await;
        // Let a (buggy) worker pick up the canceled job if it would.
        let third = t.agent.submit(raw(b"third"), Source::Local).unwrap();
        wait_state(&t, &third.id, JobState::Printed).await;
        let sent: Vec<_> = t.fake.sent().into_iter().map(|s| s.data).collect();
        assert_eq!(sent, [b"first".to_vec(), b"third".to_vec()]);
    }

    #[tokio::test]
    async fn jobs_still_queued_for_a_hidden_printer_are_not_sent() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        t.fake.block(A);
        let sending = t.agent.submit(raw(b"sending"), Source::Local).unwrap();
        eventually("first job to reach the spooler", || t.fake.is_sending(A)).await;
        let queued = t.agent.submit(raw(b"queued"), Source::Local).unwrap();

        t.agent.remove_printer(&sending.printer).unwrap();
        t.fake.unblock_all();
        // Already handed to the spooler: the OS finishes it.
        wait_state(&t, &sending.id, JobState::Printed).await;
        let failed = wait_state(&t, &queued.id, JobState::Failed).await;
        assert_eq!(failed.error.unwrap().code, ErrorCode::PrinterNotFound);
        let sent: Vec<_> = t.fake.sent().into_iter().map(|s| s.data).collect();
        assert_eq!(sent, [b"sending".to_vec()]);
    }

    #[tokio::test]
    async fn queue_is_limited_per_printer() {
        let t = TestAgent::start(FakeSystem::new(&[
            (A, PrinterState::Ready),
            (B, PrinterState::Ready),
        ]))
        .await;
        t.fake.block(A);
        t.agent.submit(raw(b"sending"), Source::Local).unwrap();
        eventually("first job to reach the spooler", || t.fake.is_sending(A)).await;
        for _ in 0..MAX_QUEUED_PER_PRINTER {
            t.agent.submit(raw(b"queued"), Source::Local).unwrap();
        }
        let err = t
            .agent
            .submit(raw(b"one too many"), Source::Local)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::QueueFull);
        // Another printer is unaffected.
        t.agent.submit(to(B, b"other"), Source::Local).unwrap();
    }

    #[tokio::test]
    async fn a_blocked_printer_does_not_delay_another() {
        let t = TestAgent::start(FakeSystem::new(&[
            (A, PrinterState::Ready),
            (B, PrinterState::Ready),
        ]))
        .await;
        t.fake.block(A);
        let stuck = t.agent.submit(to(A, b"a1"), Source::Local).unwrap();
        t.agent.submit(to(A, b"a2"), Source::Local).unwrap();
        eventually("A to be busy", || t.fake.is_sending(A)).await;
        let other = t.agent.submit(to(B, b"b1"), Source::Local).unwrap();
        wait_state(&t, &other.id, JobState::Printed).await;
        assert_eq!(
            t.agent.inner().job(&stuck.id).unwrap().state,
            JobState::Sending
        );

        t.fake.unblock_all();
        eventually("A's queue to drain", || t.fake.sent().len() == 3).await;
        let order: Vec<_> = t.fake.sent().into_iter().map(|s| s.data).collect();
        assert_eq!(order, [b"b1".to_vec(), b"a1".to_vec(), b"a2".to_vec()]);
    }

    #[tokio::test]
    async fn offline_printer_fails_without_spooling() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        // The cached status says ready; the check right before sending must
        // read the live status.
        t.fake.set_state(A, PrinterState::Offline);
        let record = t.agent.submit(raw(b"x"), Source::Local).unwrap();
        let failed = wait_state(&t, &record.id, JobState::Failed).await;
        assert_eq!(failed.error.unwrap().code, ErrorCode::PrinterOffline);
        t.fake.set_state(A, PrinterState::Paused);
        let record = t.agent.submit(raw(b"x"), Source::Local).unwrap();
        let failed = wait_state(&t, &record.id, JobState::Failed).await;
        assert_eq!(failed.error.unwrap().code, ErrorCode::PrinterPaused);
        assert!(t.fake.sent().is_empty());
    }

    #[tokio::test]
    async fn idempotency_key_returns_the_same_job_per_source() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let keyed = |key: &str| JobRequest {
            idempotency_key: Some(key.to_owned()),
            ..raw(b"x")
        };
        let inner = t.agent.inner();
        let first = inner.submit_job(keyed("order-1"), device("dev_a")).unwrap();
        assert!(first.created);
        let replay = inner.submit_job(keyed("order-1"), device("dev_a")).unwrap();
        assert!(!replay.created);
        assert_eq!(replay.record.id, first.record.id);
        // Another source has its own key space.
        let other = inner.submit_job(keyed("order-1"), device("dev_b")).unwrap();
        assert!(other.created);
        assert_ne!(other.record.id, first.record.id);

        wait_state(&t, &first.record.id, JobState::Printed).await;
        wait_state(&t, &other.record.id, JobState::Printed).await;
        // A replay after completion still prints nothing new.
        let late = inner.submit_job(keyed("order-1"), device("dev_a")).unwrap();
        assert_eq!(late.record.state, JobState::Printed);
        assert_eq!(t.fake.sent().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn idempotency_keys_expire_after_a_day() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let keyed = JobRequest {
            idempotency_key: Some("k".to_owned()),
            ..raw(b"x")
        };
        let inner = t.agent.inner();
        let first = inner.submit_job(keyed.clone(), Source::Local).unwrap();
        tokio::time::advance(IDEMPOTENCY_TTL).await;
        let again = inner.submit_job(keyed, Source::Local).unwrap();
        assert!(again.created);
        assert_ne!(again.record.id, first.record.id);
    }

    #[tokio::test]
    async fn keeps_only_the_latest_finished_records() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let first = t.agent.submit(raw(b"x"), Source::Local).unwrap();
        let mut last = first.clone();
        for _ in 0..MAX_RECORDS + 4 {
            wait_state(&t, &last.id, JobState::Printed).await;
            last = t.agent.submit(raw(b"x"), Source::Local).unwrap();
        }
        wait_state(&t, &last.id, JobState::Printed).await;
        let jobs = t.agent.jobs();
        assert_eq!(jobs.len(), MAX_RECORDS);
        assert_eq!(jobs[0].id, last.id, "newest first");
        assert!(t.agent.inner().job(&first.id).is_none());
    }

    #[tokio::test]
    async fn network_printer_receives_identical_bytes() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let receiver = std::thread::spawn(move || {
            // The first connection may be the status probe.
            loop {
                let (mut socket, _) = listener.accept().unwrap();
                let mut received = Vec::new();
                socket.read_to_end(&mut received).unwrap();
                if !received.is_empty() {
                    return received;
                }
            }
        });
        let printer = t
            .agent
            .add_network_printer(NewNetworkPrinter {
                name: " Warehouse ".to_owned(),
                host: "127.0.0.1".to_owned(),
                port: Some(port),
                protocol: None,
                path: None,
                profile: None,
            })
            .unwrap();
        assert_eq!(printer.name, "Warehouse");
        assert_eq!(
            printer.address.as_deref(),
            Some(format!("127.0.0.1:{port}").as_str())
        );
        let data: Vec<u8> = (0..=255u8).cycle().take(10_000).collect();
        let request = JobRequest {
            printer: Some(printer.id.clone()),
            ..raw(&data)
        };
        let record = t.agent.submit(request, Source::Local).unwrap();
        wait_state(&t, &record.id, JobState::Submitted).await;
        assert_eq!(receiver.join().unwrap(), data);
    }

    #[tokio::test]
    async fn unreachable_network_printer_fails_the_job() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let printer = t
            .agent
            .add_network_printer(NewNetworkPrinter {
                name: "Gone".to_owned(),
                host: "127.0.0.1".to_owned(),
                port: Some(port),
                protocol: None,
                path: None,
                profile: None,
            })
            .unwrap();
        let request = JobRequest {
            printer: Some(printer.id),
            ..raw(b"x")
        };
        let record = t.agent.submit(request, Source::Local).unwrap();
        let failed = wait_state(&t, &record.id, JobState::Failed).await;
        assert_eq!(failed.error.unwrap().code, ErrorCode::ConnectFailed);
    }

    fn document(content: JobContent, options: Option<PrintOptions>) -> JobRequest {
        JobRequest {
            printer: Some(ids::system_printer_id(A)),
            content,
            copies: None,
            idempotency_key: None,
            document_name: None,
            options,
        }
    }

    fn pdf() -> JobContent {
        JobContent::Pdf {
            data: STANDARD.encode(crate::document::test_page_pdf()),
        }
    }

    const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

    #[tokio::test]
    async fn document_jobs_are_validated_and_resolved_at_submit() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let options = PrintOptions {
            paper: Some("a4".to_owned()),
            orientation: Some(Orientation::Landscape),
            duplex: Some(Duplex::LongEdge),
            color: Some(ColorMode::Monochrome),
            scale: Some(Scale::Fit),
            pages: Some("1".to_owned()),
            tray: Some("auto".to_owned()),
            ..Default::default()
        };
        let mut request = document(pdf(), Some(options));
        request.document_name = Some("Manual".to_owned());
        request.copies = Some(2);
        let record = t.agent.submit(request, Source::Local).unwrap();
        assert_eq!(record.content_type, crate::job::ContentType::Pdf);
        let finished = wait_state(&t, &record.id, JobState::Printed).await;
        assert_eq!(finished.pages, Some(1));
        assert_eq!(finished.system_job_id, Some(1));
        let documents = t.fake.documents();
        assert_eq!(documents.len(), 1);
        let (printer, name, doc, settings) = &documents[0];
        assert_eq!(printer, A);
        assert_eq!(name, "Manual");
        let Document::Pdf(bytes) = doc else {
            panic!("expected a PDF");
        };
        assert_eq!(bytes, &crate::document::test_page_pdf());
        assert_eq!(settings.paper, PaperChoice::Id("a4".to_owned()));
        assert_eq!(settings.orientation, Some(Orientation::Landscape));
        assert_eq!(settings.duplex, Some(Duplex::LongEdge));
        assert_eq!(settings.color, Some(ColorMode::Monochrome));
        assert_eq!(settings.scale, Scale::Fit);
        assert_eq!(settings.pages, Some(std::iter::once(1..=1).collect()));
        assert_eq!(settings.tray.as_deref(), Some("auto"));
        assert_eq!(settings.copies, 2);

        let image = document(
            JobContent::Image {
                data: PNG_1X1.to_owned(),
            },
            None,
        );
        let record = t.agent.submit(image, Source::Local).unwrap();
        wait_state(&t, &record.id, JobState::Printed).await;
        assert!(matches!(
            &t.fake.documents()[1].2,
            Document::Image(bytes) if bytes.starts_with(b"\x89PNG")
        ));

        let bad_base64 = document(
            JobContent::Pdf {
                data: "%%%".to_owned(),
            },
            None,
        );
        assert_eq!(
            t.agent.submit(bad_base64, Source::Local).unwrap_err().code,
            ErrorCode::InvalidBase64
        );
        let not_pdf = document(
            JobContent::Pdf {
                data: STANDARD.encode(b"hello"),
            },
            None,
        );
        assert_eq!(
            t.agent.submit(not_pdf, Source::Local).unwrap_err().code,
            ErrorCode::InvalidDocument
        );
        let not_image = document(
            JobContent::Image {
                data: STANDARD.encode(b"hello"),
            },
            None,
        );
        assert_eq!(
            t.agent.submit(not_image, Source::Local).unwrap_err().code,
            ErrorCode::InvalidDocument
        );
        let empty_html = document(
            JobContent::Html {
                html: "  ".to_owned(),
            },
            None,
        );
        assert_eq!(
            t.agent.submit(empty_html, Source::Local).unwrap_err().code,
            ErrorCode::EmptyContent
        );

        let bad_option = document(
            pdf(),
            Some(PrintOptions {
                paper: Some("a3".to_owned()),
                ..Default::default()
            }),
        );
        assert_eq!(
            t.agent.submit(bad_option, Source::Local).unwrap_err().code,
            ErrorCode::UnsupportedOption
        );
        let options_on_raw = JobRequest {
            options: Some(PrintOptions::default()),
            ..raw(b"x")
        };
        assert_eq!(
            t.agent
                .submit(options_on_raw, Source::Local)
                .unwrap_err()
                .code,
            ErrorCode::BadRequest
        );
        assert_eq!(t.agent.jobs().len(), 2);
    }

    #[tokio::test]
    async fn document_jobs_need_a_printer_that_supports_them() {
        let fake = FakeSystem::new(&[(A, PrinterState::Ready)]);
        fake.without_documents();
        let t = TestAgent::start(fake).await;
        assert_eq!(
            t.agent
                .submit(document(pdf(), None), Source::Local)
                .unwrap_err()
                .code,
            ErrorCode::DocumentsNotSupported
        );
        assert!(t.agent.jobs().is_empty());

        let t = TestAgent::start(FakeSystem::new(&[])).await;
        let network = t
            .agent
            .add_network_printer(NewNetworkPrinter {
                name: "Warehouse".to_owned(),
                host: "127.0.0.1".to_owned(),
                port: Some(9100),
                protocol: None,
                path: None,
                profile: None,
            })
            .unwrap();
        let capabilities = t.agent.capabilities(&network.id).unwrap();
        assert!(!capabilities.documents);
        let request = document(pdf(), None);
        let request = JobRequest {
            printer: Some(network.id.clone()),
            ..request
        };
        assert_eq!(
            t.agent.submit(request, Source::Local).unwrap_err().code,
            ErrorCode::MediaRequired
        );
        assert_eq!(
            t.agent.capabilities("sys-missing").unwrap_err().code,
            ErrorCode::PrinterNotFound
        );
    }

    fn media(width_mm: f32, height_mm: Option<f32>) -> Option<Media> {
        Some(Media {
            width_mm,
            height_mm,
            gap_mm: 2.0,
        })
    }

    fn raw_printer(t: &TestAgent, port: u16, profile: PrinterProfile) -> Printer {
        t.agent
            .add_network_printer(NewNetworkPrinter {
                name: "Labels".to_owned(),
                host: "127.0.0.1".to_owned(),
                port: Some(port),
                protocol: None,
                path: None,
                profile: Some(profile),
            })
            .unwrap()
    }

    fn document_to(printer: &Printer, options: Option<PrintOptions>) -> JobRequest {
        JobRequest {
            printer: Some(printer.id.clone()),
            ..document(pdf(), options)
        }
    }

    #[tokio::test]
    async fn raw_printers_check_documents_against_the_profile_at_submit() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        let no_language = raw_printer(
            &t,
            9100,
            PrinterProfile {
                language: CommandLanguage::None,
                media: media(60.0, Some(40.0)),
                ..PrinterProfile::default()
            },
        );
        assert_eq!(
            t.agent
                .submit(document_to(&no_language, None), Source::Local)
                .unwrap_err()
                .code,
            ErrorCode::DocumentsNotSupported
        );
        let labels = raw_printer(
            &t,
            9100,
            PrinterProfile {
                media: media(60.0, Some(40.0)),
                ..PrinterProfile::default()
            },
        );
        assert_eq!(labels.protocol, Some(NetworkProtocol::Raw));
        let capabilities = t.agent.capabilities(&labels.id).unwrap();
        assert!(capabilities.documents);
        assert_eq!(capabilities.papers[0].name, "60 x 40 mm");
        for options in [
            PrintOptions {
                paper: Some("a4".to_owned()),
                ..Default::default()
            },
            PrintOptions {
                paper_size: Some(PaperSize {
                    width_mm: 100.0,
                    height_mm: 150.0,
                }),
                ..Default::default()
            },
            PrintOptions {
                duplex: Some(Duplex::ShortEdge),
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
        ] {
            assert_eq!(
                t.agent
                    .submit(document_to(&labels, Some(options.clone())), Source::Local)
                    .unwrap_err()
                    .code,
                ErrorCode::UnsupportedOption,
                "{options:?}"
            );
        }
        assert!(t.agent.jobs().is_empty());
    }

    /// Needs the raster slice (`raster::document_to_commands`).
    #[tokio::test]
    async fn bluetooth_printers_receive_rasterized_documents() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        let printer = t
            .agent
            .add_bluetooth_printer(NewBluetoothPrinter {
                profile: Some(PrinterProfile {
                    media: media(60.0, Some(40.0)),
                    ..PrinterProfile::default()
                }),
                ..bluetooth_request()
            })
            .await
            .unwrap();
        let options = PrintOptions {
            scale: Some(Scale::Fit),
            halftone: Some(Halftone::Dither),
            ..Default::default()
        };
        let record = t
            .agent
            .submit(document_to(&printer, Some(options)), Source::Local)
            .unwrap();
        let done = wait_state(&t, &record.id, JobState::Submitted).await;
        assert_eq!(done.pages, Some(1));
        assert!(!done.tracking);
        let sent = t.ble.sent();
        assert_eq!(sent.len(), 1);
        let bytes = &sent[0].3;
        assert!(bytes.starts_with(b"SIZE 60"), "{:?}", &bytes[..20]);
        assert!(bytes.windows(7).any(|window| window == b"BITMAP "));
    }

    /// Needs the raster slice (`raster::document_to_commands`).
    #[tokio::test]
    async fn raw_printers_receive_rasterized_documents() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let receiver = std::thread::spawn(move || {
            // The first connections may be status probes.
            loop {
                let (mut socket, _) = listener.accept().unwrap();
                let mut received = Vec::new();
                socket.read_to_end(&mut received).unwrap();
                if !received.is_empty() {
                    return received;
                }
            }
        });
        let printer = raw_printer(
            &t,
            port,
            PrinterProfile {
                media: media(60.0, Some(40.0)),
                ..PrinterProfile::default()
            },
        );
        let options = PrintOptions {
            scale: Some(Scale::Fit),
            halftone: Some(Halftone::Dither),
            ..Default::default()
        };
        let record = t
            .agent
            .submit(document_to(&printer, Some(options)), Source::Local)
            .unwrap();
        let done = wait_state(&t, &record.id, JobState::Submitted).await;
        assert_eq!(done.pages, Some(1));
        assert!(!done.tracking);
        let bytes = receiver.join().unwrap();
        assert!(bytes.starts_with(b"SIZE 60"), "{:?}", &bytes[..20]);
        assert!(bytes.windows(7).any(|w| w == b"BITMAP "));
    }

    fn ipp_printer(t: &TestAgent, protocol: NetworkProtocol) -> Printer {
        t.agent
            .add_network_printer(NewNetworkPrinter {
                name: "Office".to_owned(),
                host: "Printer.LAN".to_owned(),
                port: None,
                protocol: Some(protocol),
                path: Some("ipp/office".to_owned()),
                profile: None,
            })
            .unwrap()
    }

    const PIN: &str = "5f0c6b1d2e3a4f5061728394a5b6c7d8e9f00112233445566778899aabbccdde";

    #[tokio::test]
    async fn ipps_printers_are_probed_and_pinned_when_added() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        t.ipp
            .answer(Err(AgentError::new(ErrorCode::ConnectTimeout, "no answer")));
        let err = t
            .agent
            .add_network_printer(NewNetworkPrinter {
                name: "Office".to_owned(),
                host: "printer.lan".to_owned(),
                port: None,
                protocol: Some(NetworkProtocol::Ipps),
                path: None,
                profile: None,
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ConnectTimeout);
        assert!(t.agent.printers().is_empty());

        t.ipp.answer(Ok(crate::testing::ipp_info(Some(PIN))));
        let printer = ipp_printer(&t, NetworkProtocol::Ipps);
        assert_eq!(printer.protocol, Some(NetworkProtocol::Ipps));
        assert_eq!(printer.address.as_deref(), Some("printer.lan:631"));
        assert_eq!(printer.status.state, PrinterState::Ready);
        assert_eq!(printer.profile.language, CommandLanguage::None);
        assert_eq!(printer.profile.dpi, 600);
        assert_eq!(printer.profile.encoding, "utf-8");
        // The first contact trusts any certificate.
        let probe = t.ipp.probes().pop().unwrap();
        assert_eq!(probe.pin, None);
        assert!(probe.tls);
        assert_eq!(probe.path, "/ipp/office");
        let saved = std::fs::read_to_string(t.dir.path().join("config.json")).unwrap();
        assert!(saved.contains(PIN), "{saved}");
        let capabilities = t.agent.capabilities(&printer.id).unwrap();
        assert!(capabilities.documents);
        assert!(capabilities.papers.iter().any(|p| p.id == "a4"));

        // Later contacts require the pinned certificate.
        t.agent.inner().refresh_network().await;
        assert_eq!(t.ipp.probes().pop().unwrap().pin.as_deref(), Some(PIN));

        // ipps without a certificate pin cannot be added.
        t.ipp.answer(Ok(crate::testing::ipp_info(None)));
        assert!(
            t.agent
                .add_network_printer(NewNetworkPrinter {
                    name: "Bad".to_owned(),
                    host: "printer.lan".to_owned(),
                    port: None,
                    protocol: Some(NetworkProtocol::Ipps),
                    path: None,
                    profile: None,
                })
                .is_err()
        );
        assert_eq!(t.agent.printers().len(), 1);
    }

    #[tokio::test]
    async fn readdressing_a_printer_probes_the_new_connection() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let printer = raw_printer(&t, 9100, PrinterProfile::default());
        t.ipp.answer(Ok(crate::testing::ipp_info(Some(PIN))));
        let updated = t
            .agent
            .update_printer(
                &printer.id,
                PrinterUpdate {
                    protocol: Some(NetworkProtocol::Ipps),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(updated.protocol, Some(NetworkProtocol::Ipps));
        assert_eq!(updated.address.as_deref(), Some("127.0.0.1:631"));
        let probe = t.ipp.probes().pop().unwrap();
        assert_eq!(probe.path, "/ipp/print");
        assert_eq!(probe.pin, None);
        let config = lock(&t.agent.inner().config).network_printers[0].clone();
        assert_eq!(config.tls_pin.as_deref(), Some(PIN));

        // Back to RAW: path and pin go away.
        let updated = t
            .agent
            .update_printer(
                &printer.id,
                PrinterUpdate {
                    protocol: Some(NetworkProtocol::Raw),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(updated.address.as_deref(), Some("127.0.0.1:9100"));
        let config = lock(&t.agent.inner().config).network_printers[0].clone();
        assert_eq!((config.path, config.tls_pin), (None, None));

        let system = ids::system_printer_id(A);
        let err = t
            .agent
            .update_printer(
                &system,
                PrinterUpdate {
                    host: Some("10.0.0.1".to_owned()),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::SystemPrinterReadOnly);
    }

    #[tokio::test]
    async fn ipp_printers_receive_documents_and_bytes_and_are_tracked() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        t.ipp.answer(Ok(crate::testing::ipp_info(None)));
        let printer = ipp_printer(&t, NetworkProtocol::Ipp);
        t.ipp.script_job_states([
            Ok(SpoolerJob::Present {
                status: vec![SpoolerJobStatus::Printing],
                printed: false,
                deleting: false,
            }),
            Ok(SpoolerJob::Present {
                status: Vec::new(),
                printed: true,
                deleting: false,
            }),
        ]);
        let mut request = document_to(
            &printer,
            Some(PrintOptions {
                paper: Some("a4".to_owned()),
                duplex: Some(Duplex::LongEdge),
                ..Default::default()
            }),
        );
        request.document_name = Some("Report".to_owned());
        let record = t.agent.submit(request, Source::Local).unwrap();
        let done = wait_state(&t, &record.id, JobState::Printed).await;
        assert_eq!(done.system_job_id, Some(1));
        assert_eq!(done.pages, Some(1));
        let IppSent::Document {
            target,
            name,
            settings,
            ..
        } = &t.ipp.sent()[0]
        else {
            panic!("expected a document")
        };
        assert_eq!(name, "Report");
        assert_eq!(target.host, "printer.lan");
        assert!(!target.tls);
        assert_eq!(settings.paper, PaperChoice::Id("a4".to_owned()));
        assert_eq!(settings.duplex, Some(Duplex::LongEdge));

        // Bytes go out as they are; a canceled job fails.
        t.ipp.script_job_states([Ok(SpoolerJob::Ended {
            canceled: true,
            message: "canceled at the printer".to_owned(),
        })]);
        let record = t
            .agent
            .submit(
                JobRequest {
                    printer: Some(printer.id.clone()),
                    ..raw(b"%!PS")
                },
                Source::Local,
            )
            .unwrap();
        let failed = wait_state(&t, &record.id, JobState::Failed).await;
        assert_eq!(failed.error.unwrap().code, ErrorCode::JobDeleted);
        assert!(matches!(&t.ipp.sent()[1], IppSent::Raw { data, .. } if data == b"%!PS"));

        // No command language by default: label templates are refused.
        let label = JobRequest {
            printer: Some(printer.id.clone()),
            content: JobContent::Label {
                label: crate::model::LabelTemplate {
                    width_mm: 60.0,
                    height_mm: 40.0,
                    gap_mm: 2.0,
                    title: Some("x".to_owned()),
                    barcode: None,
                    lines: Vec::new(),
                },
            },
            ..raw(b"")
        };
        assert_eq!(
            t.agent.submit(label, Source::Local).unwrap_err().code,
            ErrorCode::UnsupportedLanguage
        );
    }

    #[tokio::test]
    async fn ipp_capabilities_wait_for_the_first_answer() {
        let dir = tempfile::tempdir().unwrap();
        let id = {
            let t = TestAgent::start(FakeSystem::new(&[])).await;
            t.ipp.answer(Ok(crate::testing::ipp_info(None)));
            let id = ipp_printer(&t, NetworkProtocol::Ipp).id;
            std::fs::copy(
                t.dir.path().join("config.json"),
                dir.path().join("config.json"),
            )
            .unwrap();
            id
        };
        // After a restart the printer is unknown until a probe answers.
        let t = TestAgent::start_in(FakeSystem::new(&[]), dir).await;
        assert_eq!(
            t.agent.capabilities(&id).unwrap_err().code,
            ErrorCode::PrinterOffline
        );
        t.agent.inner().refresh_network().await;
        let printer = t.agent.printers().pop().unwrap();
        assert_eq!(printer.status.state, PrinterState::Offline);
        assert_eq!(printer.status.details, vec![StatusDetail::Unreachable]);
        t.ipp.answer(Ok(crate::testing::ipp_info(None)));
        t.agent.inner().refresh_network().await;
        assert!(t.agent.capabilities(&id).unwrap().documents);
        assert_eq!(
            t.agent.printers().pop().unwrap().status.state,
            PrinterState::Ready
        );
    }

    fn still_printing() -> Result<SpoolerJob, AgentError> {
        Ok(SpoolerJob::Present {
            status: vec![SpoolerJobStatus::Printing],
            printed: false,
            deleting: false,
        })
    }

    #[tokio::test(start_paused = true)]
    async fn tracking_stops_after_thirty_minutes() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        t.fake.hold_job_state(1, still_printing());
        let submitted = t
            .agent
            .inner()
            .submit_job(document(pdf(), None), Source::Local)
            .unwrap();
        let started = Instant::now();
        let mut watch = submitted.watch;
        let record = tokio::time::timeout(
            TRACK_LIMIT + Duration::from_secs(60),
            watch.wait_for(|r| r.is_settled()),
        )
        .await
        .expect("tracking never stopped")
        .unwrap()
        .clone();
        assert!(started.elapsed() >= TRACK_LIMIT);
        assert!(started.elapsed() < TRACK_LIMIT + TRACK_INTERVAL * 2);
        assert_eq!(record.state, JobState::Submitted);
        assert!(!record.tracking);
        assert_eq!(record.spooler, None);
    }

    #[tokio::test(start_paused = true)]
    async fn tracking_stops_after_five_errors_in_a_row() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let error = || Err(AgentError::new(ErrorCode::SpoolerError, "busy"));
        // A success resets the count.
        t.fake.script_job_results(
            1,
            [
                error(),
                error(),
                error(),
                error(),
                still_printing(),
                error(),
                error(),
                error(),
                error(),
            ],
        );
        t.fake.hold_job_state(1, error());
        let submitted = t
            .agent
            .inner()
            .submit_job(document(pdf(), None), Source::Local)
            .unwrap();
        let started = Instant::now();
        let mut watch = submitted.watch;
        let record =
            tokio::time::timeout(Duration::from_secs(60), watch.wait_for(|r| r.is_settled()))
                .await
                .expect("tracking never stopped")
                .unwrap()
                .clone();
        assert_eq!(record.state, JobState::Submitted);
        assert!(!record.tracking);
        // Polls at 0, 2, …, 18 s: the tenth read is the fifth error in a row.
        let elapsed = started.elapsed();
        assert!(
            (TRACK_INTERVAL * 9..TRACK_INTERVAL * 10).contains(&elapsed),
            "{elapsed:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn tracking_polls_every_two_seconds() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        t.fake
            .script_job_states(1, [still_printing().unwrap(), still_printing().unwrap()]);
        let submitted = t
            .agent
            .inner()
            .submit_job(document(pdf(), None), Source::Local)
            .unwrap();
        let started = Instant::now();
        let mut watch = submitted.watch;
        watch
            .wait_for(|r| r.state == JobState::Printed)
            .await
            .unwrap();
        // Two "printing" answers, then gone: printed on the third poll.
        let elapsed = started.elapsed();
        assert!(
            (TRACK_INTERVAL * 2..TRACK_INTERVAL * 3).contains(&elapsed),
            "{elapsed:?}"
        );
    }

    #[tokio::test]
    async fn html_jobs_are_rendered_by_the_configured_renderer() {
        let renderer = crate::testing::FakeHtmlRenderer::ok(crate::document::test_page_pdf());
        let t = TestAgent::start_with_html(
            FakeSystem::new(&[(A, PrinterState::Ready)]),
            renderer.clone(),
        )
        .await;
        let request = document(
            JobContent::Html {
                html: "<h1>Hi</h1>".to_owned(),
            },
            Some(PrintOptions {
                paper: Some("a4".to_owned()),
                orientation: Some(Orientation::Landscape),
                ..Default::default()
            }),
        );
        let record = t.agent.submit(request, Source::Local).unwrap();
        let done = wait_state(&t, &record.id, JobState::Printed).await;
        assert_eq!(done.pages, Some(1));
        let calls = renderer.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].html, "<h1>Hi</h1>");
        assert_eq!(calls[0].page.width_mm, 297.0);
        assert_eq!(calls[0].page.height_mm, 210.0);
        assert!(calls[0].timeout > Duration::ZERO);
        let Document::Pdf(bytes) = &t.fake.documents()[0].2 else {
            panic!("expected a PDF");
        };
        assert!(bytes.starts_with(b"%PDF-"));

        // No renderer configured: refused at submit, no job is created.
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let request = document(
            JobContent::Html {
                html: "<p>x</p>".to_owned(),
            },
            None,
        );
        assert_eq!(
            t.agent.submit(request, Source::Local).unwrap_err().code,
            ErrorCode::HtmlUnavailable
        );
        assert!(t.agent.jobs().is_empty());

        let renderer = crate::testing::FakeHtmlRenderer::failing(AgentError::new(
            ErrorCode::RenderFailed,
            "boom",
        ));
        let t = TestAgent::start_with_html(FakeSystem::new(&[(A, PrinterState::Ready)]), renderer)
            .await;
        let request = document(
            JobContent::Html {
                html: "<p>x</p>".to_owned(),
            },
            None,
        );
        let record = t.agent.submit(request, Source::Local).unwrap();
        let failed = wait_state(&t, &record.id, JobState::Failed).await;
        assert_eq!(failed.error.unwrap().code, ErrorCode::RenderFailed);
    }

    #[tokio::test(start_paused = true)]
    async fn tracking_reports_spooler_status_until_printed() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        t.fake.script_job_states(
            1,
            [
                SpoolerJob::Present {
                    status: vec![SpoolerJobStatus::Queued],
                    printed: false,
                    deleting: false,
                },
                SpoolerJob::Present {
                    status: vec![SpoolerJobStatus::Printing],
                    printed: false,
                    deleting: false,
                },
                SpoolerJob::Present {
                    status: Vec::new(),
                    printed: true,
                    deleting: false,
                },
            ],
        );
        let record = t
            .agent
            .submit(document(pdf(), None), Source::Local)
            .unwrap();
        let inner = t.agent.inner();
        eventually("queued in spooler", || {
            inner.job(&record.id).is_some_and(|r| {
                r.state == JobState::Submitted
                    && r.tracking
                    && r.spooler == Some(vec![SpoolerJobStatus::Queued])
            })
        })
        .await;
        eventually("printing in spooler", || {
            inner
                .job(&record.id)
                .is_some_and(|r| r.spooler == Some(vec![SpoolerJobStatus::Printing]))
        })
        .await;
        let done = wait_state(&t, &record.id, JobState::Printed).await;
        assert!(!done.tracking);
        assert_eq!(done.spooler, None);
    }

    #[tokio::test(start_paused = true)]
    async fn deleted_spooler_jobs_fail_with_job_deleted() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        t.fake.script_job_states(
            1,
            [
                SpoolerJob::Present {
                    status: vec![SpoolerJobStatus::Paused],
                    printed: false,
                    deleting: true,
                },
                SpoolerJob::Gone,
            ],
        );
        let record = t
            .agent
            .submit(document(pdf(), None), Source::Local)
            .unwrap();
        let failed = wait_state(&t, &record.id, JobState::Failed).await;
        assert_eq!(failed.error.unwrap().code, ErrorCode::JobDeleted);
        assert!(!failed.tracking);
        assert_eq!(failed.spooler, None);
    }

    #[tokio::test(start_paused = true)]
    async fn spooler_errors_are_retried() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        t.fake.script_job_results(
            1,
            [
                Err(AgentError::new(ErrorCode::SpoolerError, "busy")),
                Ok(SpoolerJob::Present {
                    status: vec![SpoolerJobStatus::Printing],
                    printed: false,
                    deleting: false,
                }),
                Ok(SpoolerJob::Present {
                    status: Vec::new(),
                    printed: true,
                    deleting: false,
                }),
            ],
        );
        let record = t
            .agent
            .submit(document(pdf(), None), Source::Local)
            .unwrap();
        let done = wait_state(&t, &record.id, JobState::Printed).await;
        assert_eq!(done.pages, Some(1));
    }

    #[tokio::test]
    async fn test_page_queues_a_minimal_pdf() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let id = ids::system_printer_id(A);
        let capabilities = t.agent.capabilities(&id).unwrap();
        assert!(capabilities.documents);
        assert!(capabilities.papers.iter().any(|p| p.id == "a4"));

        let record = t.agent.test_page(&id).unwrap();
        assert_eq!(record.content_type, crate::job::ContentType::Pdf);
        assert_eq!(record.document_name, "Test page");
        let done = wait_state(&t, &record.id, JobState::Printed).await;
        assert_eq!(done.pages, Some(1));
        let Document::Pdf(bytes) = &t.fake.documents()[0].2 else {
            panic!("expected a PDF");
        };
        assert!(bytes.starts_with(b"%PDF-"));
        assert!(bytes.windows(5).any(|w| w == b"%%EOF"));
        assert_eq!(
            t.agent.test_page("sys-missing").unwrap_err().code,
            ErrorCode::PrinterNotFound
        );
    }

    // -----------------------------------------------------------------------
    // Kept output and thumbnails

    fn kept_record(id: &str) -> JobRecord {
        JobRecord {
            id: id.to_owned(),
            printer: "sys-1".to_owned(),
            printer_name: "Printer A".to_owned(),
            content_type: crate::job::ContentType::Raw,
            document_name: "job".to_owned(),
            copies: 1,
            state: JobState::Printed,
            error: None,
            system_job_id: None,
            pages: None,
            tracking: false,
            spooler: None,
            thumbnail: false,
            output: None,
            source: Source::Local,
            created_at: "2026-12-17T00:00:00.000Z".to_owned(),
            updated_at: "2026-12-17T00:00:00.000Z".to_owned(),
        }
    }

    /// A store holding `count` finished records `job_0`, `job_1`, …
    fn store_with_records(count: usize) -> (JobStore, Vec<String>) {
        let mut store = JobStore::default();
        let mut ids = Vec::new();
        for index in 0..count {
            let id = format!("job_{index}");
            let (sender, _watch) = watch::channel(kept_record(&id));
            store.entries.insert(
                id.clone(),
                JobEntry {
                    record: sender,
                    payload: None,
                },
            );
            store.order.push_back(id.clone());
            ids.push(id);
        }
        (store, ids)
    }

    #[test]
    fn only_the_latest_twenty_outputs_are_kept() {
        let (mut store, ids) = store_with_records(MAX_OUTPUTS + 2);
        for (index, id) in ids.iter().enumerate() {
            let (info, thumbnail, dropped) = store.keep_output(
                id,
                Some(SentOutput {
                    kind: OutputKind::Commands,
                    bytes: vec![index as u8; 4],
                }),
                None,
            );
            assert!(info.is_some());
            assert!(!thumbnail);
            store.entries[id].record.send_modify(|r| r.output = info);
            if index < MAX_OUTPUTS {
                assert!(dropped.is_empty(), "{index}");
            } else {
                let dropped_id = &ids[index - MAX_OUTPUTS];
                assert_eq!(dropped.len(), 1);
                assert_eq!(&dropped[0].id, dropped_id);
                assert_eq!(dropped[0].output, None);
                assert_eq!(store.entries[dropped_id].record.borrow().output, None);
            }
        }
        assert_eq!(store.outputs.len(), MAX_OUTPUTS);
        assert!(!store.outputs.contains_key(&ids[0]));
        assert!(!store.outputs.contains_key(&ids[1]));
        assert!(store.outputs.contains_key(&ids[2]));
        assert_eq!(store.entries[&ids[0]].record.borrow().output, None);
        assert!(store.entries[&ids[2]].record.borrow().output.is_some());
    }

    #[test]
    fn outputs_over_32_mib_are_not_kept() {
        let (mut store, ids) = store_with_records(1);
        let id = &ids[0];
        let (info, thumbnail, dropped) = store.keep_output(
            id,
            Some(SentOutput {
                kind: OutputKind::Pdf,
                bytes: vec![0; MAX_OUTPUT_BYTES + 1],
            }),
            Some(vec![1, 2, 3]),
        );
        assert!(info.is_none());
        assert!(thumbnail);
        assert!(dropped.is_empty());
        assert!(store.outputs.is_empty());
        assert!(store.output_order.is_empty());
        assert_eq!(store.thumbnails.get(id).map(|png| png.len()), Some(3));

        // One byte less is kept.
        let (info, _, _) = store.keep_output(
            id,
            Some(SentOutput {
                kind: OutputKind::Pdf,
                bytes: vec![0; MAX_OUTPUT_BYTES],
            }),
            None,
        );
        assert_eq!(
            info,
            Some(OutputInfo {
                kind: OutputKind::Pdf,
                size: MAX_OUTPUT_BYTES as u64
            })
        );
    }

    #[test]
    fn dropped_records_drop_their_outputs_and_thumbnails() {
        let (mut store, ids) = store_with_records(MAX_RECORDS + 1);
        store.keep_output(
            &ids[0],
            Some(SentOutput {
                kind: OutputKind::Commands,
                bytes: vec![7; 8],
            }),
            Some(vec![1, 2, 3]),
        );
        store.evict_records();
        assert_eq!(store.entries.len(), MAX_RECORDS);
        assert!(!store.entries.contains_key(&ids[0]));
        assert!(!store.outputs.contains_key(&ids[0]));
        assert!(!store.thumbnails.contains_key(&ids[0]));
        assert!(store.output_order.iter().all(|id| id != &ids[0]));
    }

    #[tokio::test]
    async fn document_jobs_keep_their_output_and_thumbnail() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let record = t
            .agent
            .submit(document(pdf(), None), Source::Local)
            .unwrap();
        let done = wait_state(&t, &record.id, JobState::Printed).await;
        let Document::Pdf(bytes) = &t.fake.documents()[0].2 else {
            panic!("expected a PDF");
        };
        let output = done.output.expect("the output is kept");
        assert_eq!(output.kind, OutputKind::Pdf);
        assert_eq!(output.size, bytes.len() as u64);
        assert!(done.thumbnail);
        let (info, kept) = t.agent.job_output(&record.id, None).unwrap();
        assert_eq!(info, output);
        assert_eq!(&*kept, bytes.as_slice());

        let png = t.agent.job_thumbnail(&record.id, None).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let image = image::load_from_memory(&png).unwrap();
        assert_eq!(image.width().max(image.height()), 320);
        assert!(image.to_luma8().pixels().any(|pixel| pixel[0] < 128));

        let json = serde_json::to_value(&done).unwrap();
        assert_eq!(json["thumbnail"], true);
        assert_eq!(json["output"]["kind"], "pdf");
        assert_eq!(json["output"]["size"], bytes.len());
    }

    #[tokio::test]
    async fn raw_jobs_keep_the_commands_sent_without_a_thumbnail() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let record = t.agent.submit(raw(b"PRINT 1\r\n"), Source::Local).unwrap();
        let done = wait_state(&t, &record.id, JobState::Printed).await;
        assert_eq!(
            done.output,
            Some(OutputInfo {
                kind: OutputKind::Commands,
                size: 9
            })
        );
        assert!(!done.thumbnail);
        let (info, bytes) = t.agent.job_output(&record.id, None).unwrap();
        assert_eq!(info.kind, OutputKind::Commands);
        assert_eq!(&*bytes, b"PRINT 1\r\n");
        assert_eq!(
            t.agent.job_thumbnail(&record.id, None).unwrap_err().code,
            ErrorCode::OutputUnavailable
        );
        let json = serde_json::to_value(&done).unwrap();
        assert!(json.get("thumbnail").is_none(), "{json}");
        assert_eq!(json["output"]["kind"], "commands");
    }

    #[tokio::test]
    async fn raw_printers_keep_the_commands_a_document_was_rasterized_into() {
        let t = TestAgent::start(FakeSystem::new(&[])).await;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let receiver = std::thread::spawn(move || {
            loop {
                let (mut socket, _) = listener.accept().unwrap();
                let mut received = Vec::new();
                socket.read_to_end(&mut received).unwrap();
                if !received.is_empty() {
                    return received;
                }
            }
        });
        let printer = raw_printer(
            &t,
            port,
            PrinterProfile {
                media: media(60.0, Some(40.0)),
                ..PrinterProfile::default()
            },
        );
        let record = t
            .agent
            .submit(document_to(&printer, None), Source::Local)
            .unwrap();
        let done = wait_state(&t, &record.id, JobState::Submitted).await;
        let bytes = receiver.join().unwrap();
        let output = done.output.expect("the output is kept");
        assert_eq!(output.kind, OutputKind::Commands);
        assert_eq!(output.size, bytes.len() as u64);
        let (_, kept) = t.agent.job_output(&record.id, None).unwrap();
        assert_eq!(&*kept, bytes.as_slice());
        // The thumbnail is the first 1-bit page as sent.
        assert!(done.thumbnail);
        let png = t.agent.job_thumbnail(&record.id, None).unwrap();
        let image = image::load_from_memory(&png).unwrap();
        assert!(image.width().max(image.height()) <= 320);
    }

    #[tokio::test]
    async fn output_and_thumbnail_are_visible_like_the_job() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let owner = device("phone");
        let other = device("tablet");
        let record = t
            .agent
            .submit(document(pdf(), None), owner.clone())
            .unwrap();
        wait_state(&t, &record.id, JobState::Printed).await;

        assert!(t.agent.job_output(&record.id, Some(&owner)).is_ok());
        assert!(t.agent.job_thumbnail(&record.id, Some(&owner)).is_ok());
        for (result, expected) in [
            (
                t.agent
                    .job_output(&record.id, Some(&other))
                    .unwrap_err()
                    .code,
                ErrorCode::JobNotFound,
            ),
            (
                t.agent
                    .job_thumbnail(&record.id, Some(&other))
                    .unwrap_err()
                    .code,
                ErrorCode::JobNotFound,
            ),
            (
                t.agent.job_output("job_missing", None).unwrap_err().code,
                ErrorCode::JobNotFound,
            ),
            (
                t.agent.job_thumbnail("job_missing", None).unwrap_err().code,
                ErrorCode::JobNotFound,
            ),
        ] {
            assert_eq!(result, expected);
        }
    }

    // -----------------------------------------------------------------------
    // Post-processing in the delivery pipeline

    /// Answers every HTML render with a PDF of the requested page size: two
    /// pages when the HTML says "two pages", else one, each with a black
    /// square at 5..15 mm of its top-left corner.
    #[derive(Default)]
    struct SizedHtml {
        calls: std::sync::Mutex<Vec<crate::testing::HtmlCall>>,
    }

    impl SizedHtml {
        fn calls(&self) -> Vec<crate::testing::HtmlCall> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl HtmlRenderer for SizedHtml {
        fn render(
            &self,
            html: &str,
            page: HtmlPage,
            timeout: Duration,
        ) -> Result<Vec<u8>, AgentError> {
            self.calls.lock().unwrap().push(crate::testing::HtmlCall {
                html: html.to_owned(),
                page,
                timeout,
            });
            let pages = if html.contains("two pages") { 2 } else { 1 };
            let contents: Vec<String> = (0..pages)
                .map(|_| {
                    crate::pdf_post::testing::rect(5.0, 5.0, 10.0, 10.0, f64::from(page.height_mm))
                })
                .collect();
            let contents: Vec<&str> = contents.iter().map(String::as_str).collect();
            Ok(crate::pdf_post::testing::pages_pdf(
                f64::from(page.width_mm),
                f64::from(page.height_mm),
                &contents,
            ))
        }
    }

    #[tokio::test]
    async fn html_headers_and_footers_are_composed_around_the_body() {
        let renderer = Arc::new(SizedHtml::default());
        let t = TestAgent::start_with_html(
            FakeSystem::new(&[(A, PrinterState::Ready)]),
            renderer.clone(),
        )
        .await;
        let request = document(
            JobContent::Html {
                html: "<p>two pages</p>".to_owned(),
            },
            Some(PrintOptions {
                paper: Some("a4".to_owned()),
                header: Some("<b>Header {{page}}</b>".to_owned()),
                footer: Some("<i>Page {{page}} of {{pages}}</i>".to_owned()),
                margins_mm: Some(crate::model::Margins {
                    top: 15.0,
                    right: 20.0,
                    bottom: 15.0,
                    left: 20.0,
                }),
                ..Default::default()
            }),
        );
        let record = t.agent.submit(request, Source::Local).unwrap();
        let done = wait_state(&t, &record.id, JobState::Printed).await;
        assert!(done.output.is_some());
        assert!(done.thumbnail);

        let calls = renderer.calls();
        assert_eq!(calls.len(), 2, "body and overlay");
        // The body is laid out on the page minus the margins.
        assert_eq!(calls[0].html, "<p>two pages</p>");
        assert_eq!(calls[0].page.width_mm, 170.0);
        assert_eq!(calls[0].page.height_mm, 267.0);
        // The overlay is laid out on the full page.
        assert_eq!(calls[1].page.width_mm, 210.0);
        assert_eq!(calls[1].page.height_mm, 297.0);
        assert!(
            calls[1].html.contains("Header {{page}}"),
            "{}",
            calls[1].html
        );
        assert!(
            calls[1].html.contains("Page {{page}} of {{pages}}"),
            "{}",
            calls[1].html
        );
        assert!(calls[1].html.contains("pages=2"), "{}", calls[1].html);

        let Document::Pdf(bytes) = &t.fake.documents()[0].2 else {
            panic!("expected a PDF");
        };
        let document = lopdf::Document::load_mem(bytes).unwrap();
        assert_eq!(document.get_pages().len(), 2);
        let page_id = *document.get_pages().values().next().unwrap();
        let content = String::from_utf8_lossy(&document.get_page_content(page_id)).into_owned();
        assert!(content.contains("/Body Do"), "{content}");
        assert!(content.contains("/Overlay Do"), "{content}");
        // The body's square (5..15 mm of the body page) moved into the
        // margins: 25..35 x 20..30 mm of the full page.
        let raster = crate::pdf_post::testing::rasterize_page(bytes, 1, 254);
        assert!(crate::pdf_post::testing::dark(&raster, 30.0, 25.0, 254));
        assert!(!crate::pdf_post::testing::dark(&raster, 10.0, 25.0, 254));
        // The overlay's own square is drawn at 5..15 x 5..15 mm.
        assert!(crate::pdf_post::testing::dark(&raster, 10.0, 10.0, 254));
        assert!(!crate::pdf_post::testing::dark(&raster, 30.0, 40.0, 254));
    }

    #[tokio::test]
    async fn system_printers_get_calibrated_pdfs() {
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let id = ids::system_printer_id(A);
        t.agent
            .update_printer(
                &id,
                PrinterUpdate {
                    profile: Some(PrinterProfile {
                        calibration: Calibration {
                            offset_x_mm: 10.0,
                            offset_y_mm: 5.0,
                            ..Calibration::default()
                        },
                        ..PrinterProfile::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        let content = JobContent::Pdf {
            data: STANDARD.encode(crate::pdf_post::testing::page_pdf(
                210.0,
                297.0,
                &crate::pdf_post::testing::rect(10.0, 10.0, 10.0, 10.0, 297.0),
            )),
        };
        let record = t
            .agent
            .submit(document(content, None), Source::Local)
            .unwrap();
        wait_state(&t, &record.id, JobState::Printed).await;
        let Document::Pdf(bytes) = &t.fake.documents()[0].2 else {
            panic!("expected a PDF");
        };
        let raster = crate::pdf_post::testing::rasterize_page(bytes, 1, 254);
        // The square moved right 10 mm and down 5 mm: 20..30 x 15..25 mm.
        assert!(crate::pdf_post::testing::dark(&raster, 25.0, 20.0, 254));
        assert!(!crate::pdf_post::testing::dark(&raster, 15.0, 15.0, 254));
    }
}

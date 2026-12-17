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
use crate::clock;
use crate::document::{self, PreparedDocument};
use crate::error::{AgentError, ErrorCode};
use crate::events::Event;
use crate::ids;
use crate::job::{self, JobRecord, JobRequest, JobState, Source};
use crate::net;
use crate::printers::{self, Target};
use crate::render::{HtmlPage, HtmlRenderer};
use crate::system::{Document, DocumentSettings, SpoolerJob, SystemPrinters};

pub(crate) const MAX_QUEUED_PER_PRINTER: usize = 100;
pub(crate) const MAX_RECORDS: usize = 500;
pub(crate) const IDEMPOTENCY_TTL: Duration = Duration::from_secs(24 * 60 * 60);
pub(crate) const MAX_IDEMPOTENCY_KEYS: usize = 10_000;
/// How often a tracked spooler job is polled after its first check.
const TRACK_INTERVAL: Duration = Duration::from_millis(500);
/// HTML rendering limit handed to the platform renderer.
const HTML_RENDER_TIMEOUT: Duration = Duration::from_secs(30);

/// Content waiting in the queue.
#[derive(Debug, Clone)]
enum Payload {
    Bytes(Vec<u8>),
    Document {
        document: Document,
        settings: DocumentSettings,
    },
    Html {
        html: String,
        page: HtmlPage,
        settings: DocumentSettings,
    },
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
                }
            } else {
                index += 1;
            }
        }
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

/// What sending a job produced.
struct DeliveryOutcome {
    system_job_id: Option<u32>,
    pages: Option<u32>,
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
        // job is created.
        let payload = if is_document {
            let capabilities = self.capabilities(&printer.id)?;
            if !capabilities.documents {
                return Err(AgentError::new(
                    ErrorCode::DocumentsNotSupported,
                    format!("{} does not accept document jobs", printer.name),
                ));
            }
            match document::prepare(
                request.content,
                request.options,
                &capabilities,
                request.copies,
            )? {
                PreparedDocument::Document { document, settings } => {
                    Payload::Document { document, settings }
                }
                PreparedDocument::Html {
                    html,
                    page,
                    settings,
                } => Payload::Html {
                    html,
                    page,
                    settings,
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
            let result = self.deliver(&printer_id, document_name, payload).await;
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
        document_name: String,
        payload: Payload,
    ) -> Result<DeliveryOutcome, AgentError> {
        let target = self.printer_target(printer_id).ok_or_else(|| {
            AgentError::new(
                ErrorCode::PrinterNotFound,
                "the printer was removed before the job was sent",
            )
        })?;
        let system = Arc::clone(&self.system);
        let html = self.html.clone();
        // The payload moves to the blocking thread and is freed after sending.
        tokio::task::spawn_blocking(move || match target {
            Target::System { name } => {
                send_to_system(&*system, html.as_deref(), &name, &document_name, payload)
            }
            Target::Network { host, port } => {
                let Payload::Bytes(bytes) = payload else {
                    return Err(AgentError::new(
                        ErrorCode::DocumentsNotSupported,
                        "network printers do not accept document jobs yet",
                    ));
                };
                net::send(&host, port, &bytes).map(|()| DeliveryOutcome {
                    system_job_id: None,
                    pages: None,
                })
            }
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
        let store = lock(&self.jobs);
        let Some(entry) = store.entries.get(id) else {
            return;
        };
        let mut track_id = None;
        entry.record.send_modify(|r| match result {
            Ok(outcome) => {
                r.system_job_id = outcome.system_job_id;
                if let Some(pages) = outcome.pages {
                    r.pages = Some(pages);
                }
                r.tracking = outcome.system_job_id.is_some();
                r.spooler = None;
                update(r, JobState::Submitted, None);
                track_id = outcome.system_job_id;
            }
            Err(err) => {
                r.tracking = false;
                r.spooler = None;
                update(r, JobState::Failed, Some(err));
            }
        });
        self.emit(Event::Job {
            job: entry.record.borrow().clone(),
        });
        drop(store);
        if let Some(system_job_id) = track_id {
            let inner = Arc::clone(self);
            let id = id.to_owned();
            self.runtime.spawn(async move {
                inner.track_job(id, printer_name, system_job_id).await;
            });
        }
    }

    /// Polls the OS spooler until the job printed, failed or disappeared.
    async fn track_job(self: Arc<Self>, id: String, printer_name: String, system_job_id: u32) {
        let mut deleting = false;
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
            let system = Arc::clone(&self.system);
            let name = printer_name.clone();
            let result =
                tokio::task::spawn_blocking(move || system.job_state(&name, system_job_id)).await;
            let spooler = match result {
                Ok(Ok(spooler)) => spooler,
                Ok(Err(err)) => {
                    tracing::warn!(
                        job = %id,
                        printer = %printer_name,
                        code = ?err.code,
                        error = %err.message,
                        "cannot read spooler job state; retrying"
                    );
                    continue;
                }
                Err(err) => {
                    tracing::error!(job = %id, error = %err, "spooler job state task failed");
                    continue;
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
}

/// Reads the printer's status first: the spooler would accept a job for an
/// offline printer and print it later, after the client was told it failed.
fn send_to_system(
    system: &dyn SystemPrinters,
    html: Option<&dyn HtmlRenderer>,
    name: &str,
    document_name: &str,
    payload: Payload,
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
    match payload {
        Payload::Bytes(bytes) => {
            let system_job_id = system.send_raw(name, document_name, &bytes)?;
            Ok(DeliveryOutcome {
                system_job_id,
                pages: None,
            })
        }
        Payload::Document { document, settings } => {
            let outcome = system.print_document(name, document_name, &document, &settings)?;
            Ok(DeliveryOutcome {
                system_job_id: outcome.job_id,
                pages: Some(outcome.pages),
            })
        }
        Payload::Html {
            html: source,
            page,
            settings,
        } => {
            let renderer = html.ok_or_else(|| {
                AgentError::new(ErrorCode::RenderFailed, "HTML rendering is not available")
            })?;
            let pdf = renderer
                .render(&source, page, HTML_RENDER_TIMEOUT)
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
            let document = Document::Pdf(pdf);
            let outcome = system.print_document(name, document_name, &document, &settings)?;
            Ok(DeliveryOutcome {
                system_job_id: outcome.job_id,
                pages: Some(outcome.pages),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::{Ipv4Addr, TcpListener};

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    use super::*;
    use crate::job::JobContent;
    use crate::model::{
        ColorMode, Duplex, Orientation, PrintOptions, PrinterState, Scale, SpoolerJobStatus,
    };
    use crate::printers::NewNetworkPrinter;
    use crate::system::PaperChoice;
    use crate::testing::{FakeSystem, TestAgent, eventually};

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
            ErrorCode::DocumentsNotSupported
        );
        assert_eq!(
            t.agent.capabilities("sys-missing").unwrap_err().code,
            ErrorCode::PrinterNotFound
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

        // No renderer configured: the job fails in the worker.
        let t = TestAgent::start(FakeSystem::new(&[(A, PrinterState::Ready)])).await;
        let request = document(
            JobContent::Html {
                html: "<p>x</p>".to_owned(),
            },
            None,
        );
        let record = t.agent.submit(request, Source::Local).unwrap();
        let failed = wait_state(&t, &record.id, JobState::Failed).await;
        assert_eq!(failed.error.unwrap().code, ErrorCode::RenderFailed);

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

    #[tokio::test]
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

    #[tokio::test]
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

    #[tokio::test]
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
}

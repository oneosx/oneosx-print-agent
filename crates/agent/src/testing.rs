//! Test doubles and helpers shared by the unit tests.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use tokio::sync::watch;

use crate::agent::{Agent, AgentOptions, StaticAssets, lock};
use crate::error::{AgentError, ErrorCode};
use crate::model::{PrinterState, PrinterStatus};
use crate::system::{SystemPrinter, SystemPrinters};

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

/// An agent on a temporary data dir, listening on an OS-assigned loopback
/// port. Unblocks the fake spooler on drop so blocked threads never keep
/// the test runtime alive.
pub(crate) struct TestAgent {
    pub agent: Agent,
    pub fake: Arc<FakeSystem>,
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
        let agent = Agent::start_on(
            AgentOptions {
                data_dir: dir.path().to_path_buf(),
                system: Box::new(Arc::clone(&fake)),
                assets: Some(Arc::new(FakeAssets)),
            },
            vec![0],
        )
        .await
        .unwrap();
        Self {
            agent,
            fake,
            dir,
            shutdown: watch::channel(false).0,
        }
    }

    pub(crate) fn router(&self) -> axum::Router {
        crate::http::router(Arc::clone(self.agent.inner()), self.shutdown.subscribe())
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

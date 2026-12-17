//! Per-connection state: frame reassembly, the in-flight limit, timeouts
//! and responses, independent of the platform's GATT API.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::{self, JoinHandle, JoinSet};
use tokio::time::Instant;

use super::frame::{Frames, Push, Reassembler};
use crate::agent::lock;
use crate::error::{AgentError, ErrorCode};
use crate::tunnel::{self as dispatch, Dispatcher};

/// Largest request message.
pub(super) const MAX_REQUEST: usize = 2 * 1024 * 1024;
/// Messages one connection may have in flight (receiving or awaiting
/// their response).
pub(super) const MAX_IN_FLIGHT: usize = 4;
/// A message that receives no frame for this long is dropped.
pub(super) const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// The platform side of one subscribed client.
pub(super) trait Link: Send + Sync + 'static {
    /// Largest notification the client accepts (negotiated ATT MTU − 3).
    fn frame_size(&self) -> usize;
    /// Queues a response message; its frames go out in order and are not
    /// interleaved with other messages to the same client.
    fn send(&self, frames: Frames);
}

/// The connected clients of one peripheral, keyed by a platform client id.
pub(super) struct Hub {
    runtime: Handle,
    dispatcher: Dispatcher,
    sessions: Mutex<HashMap<String, Session>>,
}

struct Session {
    input: mpsc::UnboundedSender<Vec<u8>>,
    task: JoinHandle<()>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Also cancels its requests still being dispatched, like a dropped
        // HTTP connection does.
        self.task.abort();
    }
}

impl Hub {
    pub(super) fn new(runtime: Handle, dispatcher: Dispatcher) -> Self {
        Self {
            runtime,
            dispatcher,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Starts a session for a newly subscribed client (an existing one is
    /// kept). Returns the number of clients.
    pub(super) fn connect(&self, key: &str, link: Arc<dyn Link>) -> usize {
        let mut sessions = lock(&self.sessions);
        if !sessions.contains_key(key) {
            let (input, frames) = mpsc::unbounded_channel();
            let task = self
                .runtime
                .spawn(run(frames, link, self.dispatcher.clone()));
            sessions.insert(key.to_owned(), Session { input, task });
        }
        sessions.len()
    }

    /// Ends a client's session. Returns the number of clients.
    #[cfg_attr(windows, allow(dead_code))]
    pub(super) fn disconnect(&self, key: &str) -> usize {
        let mut sessions = lock(&self.sessions);
        sessions.remove(key);
        sessions.len()
    }

    /// Ends the sessions of clients `keep` rejects. Returns the number of
    /// clients.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) fn retain(&self, keep: impl Fn(&str) -> bool) -> usize {
        let mut sessions = lock(&self.sessions);
        sessions.retain(|key, _| keep(key));
        sessions.len()
    }

    pub(super) fn contains(&self, key: &str) -> bool {
        lock(&self.sessions).contains_key(key)
    }

    pub(super) fn clients(&self) -> usize {
        lock(&self.sessions).len()
    }

    /// Hands one written frame to the client's session. `false` when the
    /// client has no session (it is not subscribed to responses).
    pub(super) fn deliver(&self, key: &str, frame: Vec<u8>) -> bool {
        lock(&self.sessions)
            .get(key)
            .is_some_and(|session| session.input.send(frame).is_ok())
    }

    pub(super) fn clear(&self) {
        // Drop the sessions outside the lock.
        let sessions = std::mem::take(&mut *lock(&self.sessions));
        drop(sessions);
    }
}

fn respond(link: &dyn Link, id: u16, message: Vec<u8>) {
    link.send(Frames::new(id, message, link.frame_size()));
}

async fn run(
    mut input: mpsc::UnboundedReceiver<Vec<u8>>,
    link: Arc<dyn Link>,
    dispatcher: Dispatcher,
) {
    let mut reassembler = Reassembler::new(MAX_REQUEST, MAX_IN_FLIGHT, IDLE_TIMEOUT);
    let mut tasks = JoinSet::new();
    let mut ids: HashMap<task::Id, u16> = HashMap::new();
    loop {
        let deadline = reassembler.next_deadline();
        let expiry = async {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(Instant::from_std(deadline)).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            frame = input.recv() => {
                let Some(frame) = frame else { break };
                match reassembler.push(&frame, Instant::now().into_std()) {
                    Push::Pending | Push::Ignored => {}
                    Push::Complete { id, message } => {
                        let dispatcher = dispatcher.clone();
                        let handle = tasks.spawn(async move { dispatcher.handle(&message).await });
                        ids.insert(handle.id(), id);
                    }
                    Push::Rejected { id, reason } => {
                        tracing::debug!(message_id = id, %reason, "rejected a Bluetooth message");
                        respond(&*link, id, dispatch::invalid_frame(&reason));
                    }
                }
            }
            Some(joined) = tasks.join_next_with_id(), if !tasks.is_empty() => {
                let (task_id, response) = match joined {
                    Ok((task_id, response)) => (task_id, response),
                    Err(err) => {
                        tracing::error!(error = %err, "a Bluetooth request failed");
                        let error = AgentError::new(ErrorCode::Internal, "the request failed");
                        (err.id(), dispatch::error_message(StatusCode::INTERNAL_SERVER_ERROR, &error))
                    }
                };
                if let Some(id) = ids.remove(&task_id) {
                    respond(&*link, id, response);
                    reassembler.finish(id);
                }
            }
            () = expiry => {
                for id in reassembler.expire(Instant::now().into_std()) {
                    let reason = format!("no frame received for {} s", IDLE_TIMEOUT.as_secs());
                    respond(&*link, id, dispatch::invalid_frame(&reason));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::routing::get;
    use serde_json::{Value, json};
    use tokio::sync::Semaphore;

    use super::*;
    use crate::bluetooth::frame::FLAG_FIRST;

    struct FakeLink {
        frame_size: usize,
        sent: mpsc::UnboundedSender<Vec<u8>>,
    }

    impl Link for FakeLink {
        fn frame_size(&self) -> usize {
            self.frame_size
        }

        fn send(&self, frames: Frames) {
            for frame in frames {
                assert!(frame.len() <= self.frame_size);
                let _ = self.sent.send(frame);
            }
        }
    }

    struct Client {
        hub: Hub,
        frames: mpsc::UnboundedReceiver<Vec<u8>>,
        responses: Reassembler,
    }

    impl Client {
        fn new(router: Router) -> Self {
            let (sent, frames) = mpsc::unbounded_channel();
            let hub = Hub::new(
                Handle::current(),
                Dispatcher::new(router, &dispatch::BLUETOOTH),
            );
            let link = Arc::new(FakeLink {
                frame_size: 23,
                sent,
            });
            assert_eq!(hub.connect("phone", link), 1);
            Self {
                hub,
                frames,
                responses: Reassembler::new(
                    dispatch::BLUETOOTH.max_response,
                    usize::MAX,
                    IDLE_TIMEOUT,
                ),
            }
        }

        fn send(&self, id: u16, request: &Value) {
            let message = serde_json::to_vec(request).unwrap();
            for frame in Frames::new(id, message, 40) {
                assert!(self.hub.deliver("phone", frame));
            }
        }

        async fn response(&mut self) -> (u16, Value) {
            loop {
                let frame = self.frames.recv().await.unwrap();
                match self.responses.push(&frame, std::time::Instant::now()) {
                    Push::Pending => {}
                    Push::Complete { id, message } => {
                        self.responses.finish(id);
                        return (id, serde_json::from_slice(&message).unwrap());
                    }
                    other => panic!("bad response frame: {other:?}"),
                }
            }
        }
    }

    fn health() -> Value {
        json!({ "method": "GET", "path": "/api/v1/health" })
    }

    #[tokio::test]
    async fn answers_requests_in_mtu_sized_frames() {
        let router = Router::new().route(
            "/api/v1/health",
            get(|| async { axum::Json(json!({ "name": "oneosx-print-agent" })) }),
        );
        let mut client = Client::new(router);
        client.send(77, &health());
        let (id, response) = client.response().await;
        assert_eq!(id, 77);
        assert_eq!(
            response,
            json!({ "status": 200, "body": { "name": "oneosx-print-agent" } })
        );
    }

    #[tokio::test]
    async fn broken_messages_get_invalid_frame() {
        let mut client = Client::new(Router::new());
        // A continuation frame for a message that never started.
        assert!(client.hub.deliver("phone", vec![0, 9, 0, b'x']));
        let (id, response) = client.response().await;
        assert_eq!(id, 9);
        assert_eq!(response["status"], 400);
        assert_eq!(response["body"]["error"]["code"], "invalid_frame");
    }

    #[tokio::test]
    async fn limits_messages_in_flight() {
        let gate = Arc::new(Semaphore::new(0));
        let router = Router::new().route(
            "/api/v1/health",
            get({
                let gate = Arc::clone(&gate);
                move || async move {
                    gate.acquire().await.unwrap().forget();
                    "done"
                }
            }),
        );
        let mut client = Client::new(router);
        for id in 1..=MAX_IN_FLIGHT as u16 {
            client.send(id, &health());
        }
        client.send(100, &health());
        let (id, response) = client.response().await;
        assert_eq!(id, 100);
        assert_eq!(response["body"]["error"]["code"], "invalid_frame");

        gate.add_permits(MAX_IN_FLIGHT);
        let mut done: Vec<u16> = Vec::new();
        for _ in 0..MAX_IN_FLIGHT {
            let (id, response) = client.response().await;
            assert_eq!(response["status"], 200);
            done.push(id);
        }
        done.sort_unstable();
        assert_eq!(done, (1..=MAX_IN_FLIGHT as u16).collect::<Vec<_>>());

        // Slots are free again.
        gate.add_permits(1);
        client.send(101, &health());
        assert_eq!(client.response().await.0, 101);
    }

    #[tokio::test(start_paused = true)]
    async fn incomplete_messages_time_out() {
        let mut client = Client::new(Router::new());
        let mut frame = vec![FLAG_FIRST, 5, 0];
        frame.extend_from_slice(&100u32.to_le_bytes());
        frame.extend_from_slice(&0u32.to_le_bytes());
        assert!(client.hub.deliver("phone", frame));
        let started = Instant::now();
        let (id, response) = client.response().await;
        assert_eq!(id, 5);
        assert_eq!(response["body"]["error"]["code"], "invalid_frame");
        assert!(started.elapsed() >= IDLE_TIMEOUT);
    }

    #[tokio::test]
    async fn unknown_and_disconnected_clients_get_nothing() {
        let client = Client::new(Router::new());
        assert!(!client.hub.deliver("laptop", vec![FLAG_FIRST, 0, 0]));
        assert!(client.hub.contains("phone"));
        assert_eq!(client.hub.disconnect("phone"), 0);
        assert!(!client.hub.deliver("phone", vec![FLAG_FIRST, 0, 0]));
        assert_eq!(client.hub.clients(), 0);
    }
}

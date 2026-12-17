//! Connected agents and their pending requests. Nothing is persisted: an
//! agent is known while its WebSocket is open.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use axum::body::Bytes;
use tokio::sync::{Notify, mpsc, oneshot};

/// Agent id → its current connection.
#[derive(Default)]
pub struct Hub {
    agents: Mutex<HashMap<String, Arc<AgentConn>>>,
    serial: AtomicU64,
}

/// Frames queued for one agent's socket; the pending limit bounds it.
const OUTBOX_CAPACITY: usize = 16;

impl Hub {
    /// Registers a new connection for `agent_id`, replacing (and closing)
    /// the previous one. Returns the connection and its outgoing frames.
    pub fn register(&self, agent_id: &str) -> (Arc<AgentConn>, mpsc::Receiver<String>) {
        let (outbox, frames) = mpsc::channel(OUTBOX_CAPACITY);
        let conn = Arc::new(AgentConn {
            agent_id: agent_id.to_owned(),
            serial: self.serial.fetch_add(1, Ordering::Relaxed),
            outbox,
            pending: Mutex::new(Pending::default()),
            replaced: Notify::new(),
        });
        let old = lock(&self.agents).insert(agent_id.to_owned(), Arc::clone(&conn));
        if let Some(old) = old {
            old.close();
            old.replaced.notify_one();
        }
        (conn, frames)
    }

    /// The connection of `agent_id`, if it is online.
    pub fn get(&self, agent_id: &str) -> Option<Arc<AgentConn>> {
        lock(&self.agents).get(agent_id).cloned()
    }

    /// Removes `conn` unless a newer connection replaced it, and fails its
    /// pending requests.
    pub fn unregister(&self, conn: &AgentConn) {
        {
            let mut agents = lock(&self.agents);
            if agents
                .get(&conn.agent_id)
                .is_some_and(|current| current.serial == conn.serial)
            {
                agents.remove(&conn.agent_id);
            }
        }
        conn.close();
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.agents).is_empty()
    }
}

/// One agent WebSocket.
pub struct AgentConn {
    pub agent_id: String,
    serial: u64,
    outbox: mpsc::Sender<String>,
    pending: Mutex<Pending>,
    /// Signalled when a newer connection of the same agent took over.
    pub replaced: Notify,
}

#[derive(Default)]
struct Pending {
    next_id: u64,
    waiting: HashMap<u64, oneshot::Sender<Bytes>>,
    closed: bool,
}

/// Why a request cannot be forwarded.
#[derive(Debug, PartialEq, Eq)]
pub enum StartError {
    /// The connection is gone.
    Offline,
    /// The agent already has the maximum number of pending requests.
    Busy,
}

impl AgentConn {
    /// Reserves a request id; the response arrives on the receiver, which
    /// fails when the connection closes. Pair it with [`PendingGuard`].
    pub fn start(
        self: &Arc<Self>,
        max_pending: usize,
    ) -> Result<(PendingGuard, oneshot::Receiver<Bytes>), StartError> {
        let mut pending = lock(&self.pending);
        if pending.closed {
            return Err(StartError::Offline);
        }
        if pending.waiting.len() >= max_pending {
            return Err(StartError::Busy);
        }
        let id = pending.next_id;
        pending.next_id += 1;
        let (sender, receiver) = oneshot::channel();
        pending.waiting.insert(id, sender);
        let guard = PendingGuard {
            conn: Arc::clone(self),
            id,
        };
        Ok((guard, receiver))
    }

    /// Queues a text frame for the socket; false when the connection is gone.
    pub async fn send(&self, frame: String) -> bool {
        self.outbox.send(frame).await.is_ok()
    }

    /// Hands an agent response to the waiting client. Unknown ids (timed
    /// out, client gone) are dropped.
    pub fn deliver(&self, id: u64, envelope: Bytes) {
        let sender = lock(&self.pending).waiting.remove(&id);
        if let Some(sender) = sender {
            // The client may have gone in the meantime.
            let _ = sender.send(envelope);
        }
    }

    /// Fails every pending request and refuses new ones.
    pub fn close(&self) {
        let mut pending = lock(&self.pending);
        pending.closed = true;
        pending.waiting.clear();
    }

    #[cfg(test)]
    pub fn pending_count(&self) -> usize {
        lock(&self.pending).waiting.len()
    }
}

/// A reserved request; dropping it (answered, timed out, client gone)
/// frees the slot.
pub struct PendingGuard {
    conn: Arc<AgentConn>,
    id: u64,
}

impl PendingGuard {
    pub fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        lock(&self.conn.pending).waiting.remove(&self.id);
    }
}

/// Locks a mutex whose data stays consistent even if a holder panicked.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_requests_are_limited_and_freed() {
        let hub = Hub::default();
        let (conn, _frames) = hub.register("a");
        let (first, mut answer) = conn.start(2).unwrap();
        let (second, _) = conn.start(2).unwrap();
        assert_ne!(first.id(), second.id());
        assert_eq!(conn.start(2).err(), Some(StartError::Busy));
        drop(second);
        conn.deliver(first.id(), Bytes::from_static(b"{}"));
        assert_eq!(answer.try_recv().unwrap(), Bytes::from_static(b"{}"));
        drop(first);
        assert_eq!(conn.pending_count(), 0);
    }

    #[test]
    fn replacement_fails_the_old_connection_but_keeps_the_new_one() {
        let hub = Hub::default();
        let (old, _old_frames) = hub.register("a");
        let (_guard, mut answer) = old.start(4).unwrap();
        let (new, _new_frames) = hub.register("a");
        // The old connection's requests fail, it takes no new ones.
        assert!(answer.try_recv().is_err());
        assert_eq!(old.start(4).err(), Some(StartError::Offline));
        // Its late cleanup leaves the new connection in place.
        hub.unregister(&old);
        assert_eq!(hub.get("a").map(|conn| conn.serial), Some(new.serial));
        hub.unregister(&new);
        assert!(hub.get("a").is_none());
        assert!(hub.is_empty());
    }
}

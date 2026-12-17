//! Virtual RAW ports: the agent listens on TCP ports the way a network
//! printer listens on 9100 and prints what a connection sends, unchanged,
//! on a chosen printer.
//!
//! A connection's bytes become one raw job when the sender closes the
//! connection, or after [`IDLE_AFTER_DATA`] without data once some arrived
//! (many senders keep the socket open). A connection that sends nothing for
//! [`IDLE_WITHOUT_DATA`] is closed without a job, and one that sends more
//! than [`MAX_JOB_BYTES`] is dropped without a job. Jobs enter the normal
//! queue with [`Source::RawPort`], so the printer's queue serializes
//! concurrent senders.
//!
//! Ports are opt-in. A port without `lan` listens on 127.0.0.1 only; a
//! `lan` port listens on all interfaces, and only while LAN access is on.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;

use crate::agent::{Inner, ServiceState, lock};
use crate::error::{AgentError, ErrorCode};
use crate::events::Event;
use crate::ids;
use crate::job::{JobContent, JobRequest, Source};

/// A job ends this long after the last data once some arrived.
pub(crate) const IDLE_AFTER_DATA: Duration = Duration::from_secs(5);
/// A connection that sends nothing for this long is closed without a job.
pub(crate) const IDLE_WITHOUT_DATA: Duration = Duration::from_secs(30);
/// Larger jobs are dropped with their connection.
pub(crate) const MAX_JOB_BYTES: usize = 48 * 1024 * 1024;
/// Connections a port serves at once; more are closed right away, which
/// bounds the memory buffered jobs can take.
const MAX_CONNECTIONS: usize = 8;
const READ_CHUNK: usize = 64 * 1024;
/// Pause after a failed accept (e.g. out of file descriptors).
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// A configured port, as stored in the configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawPortConfig {
    pub id: String,
    pub port: u16,
    /// Target printer id.
    pub printer: String,
    pub lan: bool,
}

/// A port to add; see [`crate::Agent::add_raw_port`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewRawPort {
    pub port: u16,
    /// Target printer id.
    pub printer: String,
    /// Listen on all interfaces (while LAN access is on) instead of
    /// 127.0.0.1 only.
    pub lan: bool,
}

/// A configured port and its state. Mirrored by `RawPort` in
/// `ui/src/api.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawPort {
    /// `raw-` + 16 hex chars.
    pub id: String,
    pub port: u16,
    /// Target printer id.
    pub printer: String,
    /// `None` when the printer no longer exists; jobs then fail to queue.
    pub printer_name: Option<String>,
    /// `false`: 127.0.0.1 only; `true`: all interfaces, only while LAN
    /// access runs.
    pub lan: bool,
    pub status: RawPortState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum RawPortState {
    Listening,
    /// A LAN port while LAN access is off.
    Inactive,
    /// The port could not be bound (`listen_failed` with the OS reason).
    Failed {
        error: AgentError,
    },
}

/// Job boundaries; tests shorten them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub idle_after_data: Duration,
    pub idle_without_data: Duration,
    pub max_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            idle_after_data: IDLE_AFTER_DATA,
            idle_without_data: IDLE_WITHOUT_DATA,
            max_bytes: MAX_JOB_BYTES,
        }
    }
}

/// Listener state of every configured port. Lock order: `switch` →
/// `config` → `printers` → `listeners`.
#[derive(Default)]
pub(crate) struct RawPorts {
    /// Serializes reconciling, so states and events cannot reorder.
    switch: Mutex<()>,
    listeners: Mutex<HashMap<String, Listener>>,
    /// The list last sent in a `rawPorts` event.
    announced: Mutex<Vec<RawPort>>,
    limits: Mutex<Limits>,
}

impl RawPorts {
    #[cfg(test)]
    pub(crate) fn set_limits(&self, limits: Limits) {
        *lock(&self.limits) = limits;
    }
}

struct Listener {
    /// The configuration the listener was started for.
    entry: RawPortConfig,
    /// The address it listens on; `None` while inactive or failed.
    bound: Option<Ipv4Addr>,
    state: RawPortState,
    running: Option<Running>,
}

/// A listening port. Dropping it stops the accept loop and every open
/// connection (without a job).
struct Running {
    _stop: watch::Sender<()>,
    task: JoinHandle<()>,
}

impl Listener {
    fn stop(self) -> Option<JoinHandle<()>> {
        self.running.map(|running| {
            tracing::info!(port = self.entry.port, "RAW port closed");
            running.task
        })
    }
}

/// Drops entries a hand-edited file may have broken, keeping the rest.
pub(crate) fn sanitize(ports: &mut Vec<RawPortConfig>) {
    let mut ids = HashSet::new();
    let mut numbers = HashSet::new();
    ports.retain(|entry| {
        let valid = is_raw_port_id(&entry.id)
            && entry.port != 0
            && !entry.printer.is_empty()
            && ids.insert(entry.id.clone())
            && numbers.insert(entry.port);
        if !valid {
            tracing::error!(entry = %entry.id, port = entry.port, "dropping invalid RAW port from the configuration");
        }
        valid
    });
}

fn is_raw_port_id(id: &str) -> bool {
    id.strip_prefix("raw-").is_some_and(|hex| {
        hex.len() == 16
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn bad_request(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::BadRequest, message)
}

impl Inner {
    pub(crate) fn raw_port_list(&self) -> Vec<RawPort> {
        let printers = self.printer_list();
        let entries = lock(&self.config).raw_ports.clone();
        let listeners = lock(&self.raw_ports.listeners);
        entries
            .into_iter()
            .map(|entry| RawPort {
                printer_name: printers
                    .iter()
                    .find(|printer| printer.id == entry.printer)
                    .map(|printer| printer.name.clone()),
                status: listeners
                    .get(&entry.id)
                    .map_or(RawPortState::Inactive, |listener| listener.state.clone()),
                id: entry.id,
                port: entry.port,
                printer: entry.printer,
                lan: entry.lan,
            })
            .collect()
    }

    pub(crate) fn add_raw_port(self: &Arc<Self>, new: NewRawPort) -> Result<RawPort, AgentError> {
        if new.port == 0 {
            return Err(bad_request("port must be 1 to 65535"));
        }
        if self.is_http_port(new.port) {
            return Err(bad_request(format!(
                "port {} belongs to the agent's HTTP service",
                new.port
            )));
        }
        self.resolve_printer(Some(&new.printer))?;
        let id = format!("raw-{}", ids::hex(&ids::random_bytes::<8>()?));
        self.update_config(|config| {
            if config.raw_ports.iter().any(|entry| entry.port == new.port) {
                return Err(bad_request(format!(
                    "port {} is already a RAW port",
                    new.port
                )));
            }
            let at = config
                .raw_ports
                .partition_point(|entry| entry.port < new.port);
            config.raw_ports.insert(
                at,
                RawPortConfig {
                    id: id.clone(),
                    port: new.port,
                    printer: new.printer.clone(),
                    lan: new.lan,
                },
            );
            Ok(())
        })?;
        tracing::info!(raw_port = %id, port = new.port, printer = %new.printer, lan = new.lan, "RAW port added");
        // Stopped listeners end on their own.
        drop(self.sync_raw_ports());
        self.raw_port_list()
            .into_iter()
            .find(|port| port.id == id)
            .ok_or_else(|| AgentError::new(ErrorCode::Internal, "the RAW port vanished"))
    }

    /// Stops listening (open connections end without a job) and forgets the
    /// port. Errors: `not_found`.
    pub(crate) fn remove_raw_port(self: &Arc<Self>, id: &str) -> Result<(), AgentError> {
        self.update_config(|config| {
            let before = config.raw_ports.len();
            config.raw_ports.retain(|entry| entry.id != id);
            if config.raw_ports.len() == before {
                return Err(AgentError::new(
                    ErrorCode::NotFound,
                    format!("no RAW port {id:?}"),
                ));
            }
            Ok(())
        })?;
        tracing::info!(raw_port = %id, "RAW port removed");
        drop(self.sync_raw_ports());
        Ok(())
    }

    /// Brings the listeners in line with the configuration and the LAN
    /// setting, waiting until stopped listeners have closed their ports.
    /// Call after LAN access was switched.
    pub(crate) async fn reconcile_raw_ports(self: &Arc<Self>) {
        for task in self.sync_raw_ports() {
            // A cancelled or panicked accept loop has ended too.
            let _ = task.await;
        }
    }

    /// Starts, stops and retries listeners to match the configuration and
    /// the LAN setting; emits `rawPorts` when the list changed. Returns the
    /// tasks of stopped listeners: they end promptly, awaiting them makes
    /// sure their ports are closed.
    pub(crate) fn sync_raw_ports(self: &Arc<Self>) -> Vec<JoinHandle<()>> {
        let _switch = lock(&self.raw_ports.switch);
        let (entries, lan) = {
            let config = lock(&self.config);
            (config.raw_ports.clone(), config.lan_enabled)
        };
        let limits = *lock(&self.raw_ports.limits);
        let mut stopped = Vec::new();
        {
            let mut listeners = lock(&self.raw_ports.listeners);
            let configured: HashSet<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
            let gone: Vec<String> = listeners
                .keys()
                .filter(|id| !configured.contains(id.as_str()))
                .cloned()
                .collect();
            for id in gone {
                stopped.extend(listeners.remove(&id).and_then(Listener::stop));
            }
            for entry in &entries {
                let wanted = match (entry.lan, lan) {
                    (false, _) => Some(Ipv4Addr::LOCALHOST),
                    (true, true) => Some(Ipv4Addr::UNSPECIFIED),
                    (true, false) => None,
                };
                if let Some(current) = listeners.get(&entry.id)
                    && current.entry == *entry
                    && current.bound == wanted
                    && (wanted.is_none() || current.running.is_some())
                {
                    continue;
                }
                stopped.extend(listeners.remove(&entry.id).and_then(Listener::stop));
                let listener = match wanted {
                    None => Listener {
                        entry: entry.clone(),
                        bound: None,
                        state: RawPortState::Inactive,
                        running: None,
                    },
                    Some(ip) => self.listen(entry, ip, limits),
                };
                listeners.insert(entry.id.clone(), listener);
            }
        }
        let ports = self.raw_port_list();
        let mut announced = lock(&self.raw_ports.announced);
        if *announced != ports {
            *announced = ports.clone();
            // Sent under the switch so concurrent changes cannot reorder.
            self.emit(Event::RawPorts { ports });
        }
        stopped
    }

    fn is_http_port(&self, port: u16) -> bool {
        self.ports.contains(&port)
            || matches!(&*lock(&self.service), ServiceState::Running { port: http, .. } if *http == port)
    }

    fn listen(self: &Arc<Self>, entry: &RawPortConfig, ip: Ipv4Addr, limits: Limits) -> Listener {
        let failed = |error: AgentError| {
            tracing::warn!(port = entry.port, %ip, error = %error.message, "RAW port cannot listen");
            Listener {
                entry: entry.clone(),
                bound: None,
                state: RawPortState::Failed { error },
                running: None,
            }
        };
        // A hand-edited configuration may name the HTTP port; on some
        // systems a specific address could take connections from it.
        if self.is_http_port(entry.port) {
            return failed(AgentError::new(
                ErrorCode::ListenFailed,
                format!("port {} belongs to the agent's HTTP service", entry.port),
            ));
        }
        let listener = {
            let _runtime = self.runtime.enter();
            std::net::TcpListener::bind((ip, entry.port))
                .and_then(|listener| {
                    listener.set_nonblocking(true)?;
                    Ok(listener)
                })
                .and_then(TcpListener::from_std)
        };
        let listener = match listener {
            Ok(listener) => listener,
            Err(err) => {
                return failed(AgentError::new(
                    ErrorCode::ListenFailed,
                    format!("cannot listen on {ip}:{}: {err}", entry.port),
                ));
            }
        };
        tracing::info!(port = entry.port, %ip, printer = %entry.printer, "RAW port listening");
        let (stop, stopped) = watch::channel(());
        let task = self.runtime.spawn(accept_loop(
            listener,
            stopped,
            Connection {
                inner: Arc::downgrade(self),
                port: entry.port,
                printer: entry.printer.clone(),
                limits,
            },
        ));
        Listener {
            entry: entry.clone(),
            bound: Some(ip),
            state: RawPortState::Listening,
            running: Some(Running { _stop: stop, task }),
        }
    }
}

/// What a port's connections share.
#[derive(Clone)]
struct Connection {
    inner: Weak<Inner>,
    port: u16,
    printer: String,
    limits: Limits,
}

/// Accepts connections until the listener's [`Running`] is dropped.
async fn accept_loop(listener: TcpListener, mut stop: watch::Receiver<()>, port: Connection) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let accepted = tokio::select! {
            _ = stop.changed() => return,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((stream, peer)) => {
                let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
                    tracing::warn!(port = port.port, client = %peer.ip(), "too many connections on the RAW port; closing one");
                    continue;
                };
                let connection = port.clone();
                let stop = stop.clone();
                tokio::spawn(async move {
                    connection.serve(stream, peer.ip(), stop).await;
                    drop(slot);
                });
            }
            Err(err) => {
                tracing::warn!(port = port.port, error = %err, "accepting a RAW port connection failed");
                tokio::time::sleep(ACCEPT_RETRY).await;
            }
        }
    }
}

impl Connection {
    async fn serve(self, stream: TcpStream, client: IpAddr, mut stop: watch::Receiver<()>) {
        let Some(data) = self.receive(stream, client, &mut stop).await else {
            return;
        };
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let (port, bytes) = (self.port, data.len());
        let printer = self.printer;
        // Encoding (and decoding again) up to 48 MiB takes a while.
        let submitted = tokio::task::spawn_blocking(move || {
            let content = JobContent::Raw {
                data: STANDARD.encode(&data),
            };
            drop(data);
            let request = JobRequest {
                printer: Some(printer),
                content,
                copies: None,
                idempotency_key: None,
                document_name: Some(format!("RAW :{port} {client}")),
                options: None,
            };
            inner.submit_job(
                request,
                Source::RawPort {
                    port,
                    client: client.to_string(),
                },
            )
        })
        .await
        .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))
        .and_then(|submitted| submitted);
        match submitted {
            Ok(submitted) => {
                tracing::info!(job = %submitted.record.id, port, %client, bytes, "RAW port job received");
            }
            Err(error) => {
                tracing::warn!(port, %client, bytes, code = ?error.code, error = %error.message, "RAW port job refused");
            }
        }
    }

    /// Reads a connection up to its job boundary and closes it. `None`: no
    /// job (nothing sent, too much, a read error, or the port stopped).
    async fn receive(
        &self,
        stream: TcpStream,
        client: IpAddr,
        stop: &mut watch::Receiver<()>,
    ) -> Option<Vec<u8>> {
        let port = self.port;
        let mut data = Vec::new();
        let mut chunk = vec![0; READ_CHUNK];
        loop {
            let idle = if data.is_empty() {
                self.limits.idle_without_data
            } else {
                self.limits.idle_after_data
            };
            let ready = tokio::select! {
                _ = stop.changed() => return None,
                ready = tokio::time::timeout(idle, stream.readable()) => ready,
            };
            match ready {
                Err(_) if data.is_empty() => {
                    tracing::debug!(port, %client, "RAW port connection sent nothing; closing it");
                    return None;
                }
                // Idle after data: the job is complete.
                Err(_) => return Some(data),
                Ok(Err(err)) => {
                    tracing::warn!(port, %client, error = %err, "RAW port connection failed; no job");
                    return None;
                }
                Ok(Ok(())) => {}
            }
            match stream.try_read(&mut chunk) {
                Ok(0) if data.is_empty() => {
                    tracing::debug!(port, %client, "RAW port connection closed without data");
                    return None;
                }
                Ok(0) => return Some(data),
                Ok(read) => {
                    if data.len() + read > self.limits.max_bytes {
                        tracing::warn!(
                            port,
                            %client,
                            max_bytes = self.limits.max_bytes,
                            "RAW port job too large; dropping the connection without a job"
                        );
                        return None;
                    }
                    data.extend_from_slice(&chunk[..read]);
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => {
                    tracing::warn!(port, %client, error = %err, "RAW port connection failed; no job");
                    return None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::SettingsUpdate;
    use crate::job::ContentType;
    use crate::model::PrinterState;
    use crate::testing::{FakeSystem, TestAgent, eventually, within};

    const IDLE: Duration = Duration::from_millis(200);

    async fn agent() -> (TestAgent, String) {
        let t = TestAgent::start(FakeSystem::new(&[("Label", PrinterState::Ready)])).await;
        t.agent.inner().raw_ports.set_limits(Limits {
            idle_after_data: IDLE,
            idle_without_data: IDLE,
            max_bytes: 1024,
        });
        let printer = ids::system_printer_id("Label");
        (t, printer)
    }

    /// A port nothing listens on right now.
    fn free_port() -> u16 {
        std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    fn add(t: &TestAgent, printer: &str, lan: bool) -> RawPort {
        t.agent
            .add_raw_port(NewRawPort {
                port: free_port(),
                printer: printer.to_owned(),
                lan,
            })
            .unwrap()
    }

    async fn connect(port: u16) -> std::io::Result<TcpStream> {
        TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await
    }

    async fn send(port: u16, data: &[u8]) {
        let mut stream = connect(port).await.unwrap();
        stream.write_all(data).await.unwrap();
    }

    fn lan(on: bool) -> SettingsUpdate {
        SettingsUpdate {
            lan_enabled: Some(on),
            ..SettingsUpdate::default()
        }
    }

    #[tokio::test]
    async fn bytes_reach_the_printer_unchanged_as_one_job() {
        let (t, printer) = agent().await;
        let port = add(&t, &printer, false);
        assert_eq!(port.status, RawPortState::Listening);
        assert_eq!(port.printer_name.as_deref(), Some("Label"));
        let mut stream = connect(port.port).await.unwrap();
        stream.write_all(b"SIZE 50 mm\r\n").await.unwrap();
        stream.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        stream.write_all(&[0x00, 0xff, 0x1b, b'\n']).await.unwrap();
        drop(stream);
        eventually("the job", || !t.fake.sent().is_empty()).await;
        let sent = t.fake.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].printer, "Label");
        assert_eq!(sent[0].data, b"SIZE 50 mm\r\n\x00\xff\x1b\n");
        let jobs = t.agent.jobs();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].content_type, ContentType::Raw);
        assert_eq!(
            jobs[0].document_name,
            format!("RAW :{} 127.0.0.1", port.port)
        );
        assert_eq!(
            jobs[0].source,
            Source::RawPort {
                port: port.port,
                client: "127.0.0.1".to_owned()
            }
        );
    }

    #[tokio::test]
    async fn idle_after_data_ends_the_job_and_the_connection() {
        let (t, printer) = agent().await;
        let port = add(&t, &printer, false);
        let mut stream = connect(port.port).await.unwrap();
        stream.write_all(b"first").await.unwrap();
        // The socket stays open; the pause ends the job.
        eventually("the job", || t.fake.sent().len() == 1).await;
        assert_eq!(t.fake.sent()[0].data, b"first");
        let mut rest = Vec::new();
        assert_eq!(within(stream.read_to_end(&mut rest)).await.unwrap(), 0);
        // Pauses shorter than the idle time do not split a job.
        let mut stream = connect(port.port).await.unwrap();
        for part in [&b"a"[..], b"b", b"c"] {
            stream.write_all(part).await.unwrap();
            tokio::time::sleep(IDLE / 4).await;
        }
        drop(stream);
        eventually("the second job", || t.fake.sent().len() == 2).await;
        assert_eq!(t.fake.sent()[1].data, b"abc");
    }

    #[tokio::test]
    async fn connections_without_data_make_no_job() {
        let (t, printer) = agent().await;
        let port = add(&t, &printer, false);
        drop(connect(port.port).await.unwrap());
        // Idle without data: the agent closes the connection.
        let mut idle = connect(port.port).await.unwrap();
        let mut rest = Vec::new();
        assert_eq!(within(idle.read_to_end(&mut rest)).await.unwrap(), 0);
        send(port.port, b"after").await;
        eventually("the job", || t.fake.sent().len() == 1).await;
        tokio::time::sleep(IDLE).await;
        assert_eq!(t.agent.jobs().len(), 1);
        assert_eq!(t.fake.sent()[0].data, b"after");
    }

    #[tokio::test]
    async fn jobs_over_the_cap_are_dropped() {
        let (t, printer) = agent().await;
        let port = add(&t, &printer, false);
        let mut stream = connect(port.port).await.unwrap();
        // The agent may reset the connection while we still write.
        let _ = stream.write_all(&[7; 1025]).await;
        let mut rest = Vec::new();
        let _ = within(stream.read_to_end(&mut rest)).await;
        drop(stream);
        send(port.port, &[8; 1024]).await;
        eventually("the job at the cap", || t.fake.sent().len() == 1).await;
        tokio::time::sleep(IDLE).await;
        assert_eq!(t.fake.sent().len(), 1);
        assert_eq!(t.fake.sent()[0].data, [8; 1024]);
    }

    #[tokio::test]
    async fn local_ports_listen_on_loopback_only() {
        let (t, printer) = agent().await;
        let port = add(&t, &printer, false);
        let bound = lock(&t.agent.inner().raw_ports.listeners)[&port.id].bound;
        assert_eq!(bound, Some(Ipv4Addr::LOCALHOST));
        // Also with LAN access on.
        t.agent.update_settings(lan(true)).await.unwrap();
        let bound = lock(&t.agent.inner().raw_ports.listeners)[&port.id].bound;
        assert_eq!(bound, Some(Ipv4Addr::LOCALHOST));
        for address in crate::server::lan_addresses() {
            let attempt = tokio::time::timeout(
                Duration::from_secs(1),
                TcpStream::connect(SocketAddr::from((address, port.port))),
            )
            .await;
            assert!(
                !matches!(attempt, Ok(Ok(_))),
                "{address} reached a loopback-only port"
            );
        }
    }

    #[tokio::test]
    async fn lan_ports_listen_only_while_lan_access_is_on() {
        let (t, printer) = agent().await;
        let port = add(&t, &printer, true);
        assert_eq!(port.status, RawPortState::Inactive);
        assert!(connect(port.port).await.is_err());

        let mut events = t.agent.subscribe();
        t.agent.update_settings(lan(true)).await.unwrap();
        let ports = t.agent.raw_ports();
        assert_eq!(ports[0].status, RawPortState::Listening);
        let bound = lock(&t.agent.inner().raw_ports.listeners)[&port.id].bound;
        assert_eq!(bound, Some(Ipv4Addr::UNSPECIFIED));
        let mut announced = false;
        while let Ok(event) = events.try_recv() {
            announced |= event
                == Event::RawPorts {
                    ports: ports.clone(),
                };
        }
        assert!(announced);
        send(port.port, b"lan").await;
        eventually("the job", || t.fake.sent().len() == 1).await;

        t.agent.update_settings(lan(false)).await.unwrap();
        assert_eq!(t.agent.raw_ports()[0].status, RawPortState::Inactive);
        assert!(connect(port.port).await.is_err());
    }

    #[tokio::test]
    async fn a_port_that_cannot_be_bound_is_saved_as_failed() {
        let (t, printer) = agent().await;
        let taken = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let number = taken.local_addr().unwrap().port();
        let port = t
            .agent
            .add_raw_port(NewRawPort {
                port: number,
                printer: printer.clone(),
                lan: false,
            })
            .unwrap();
        let RawPortState::Failed { error } = &port.status else {
            panic!("expected a failure, got {:?}", port.status);
        };
        assert_eq!(error.code, ErrorCode::ListenFailed);
        assert_eq!(t.agent.raw_ports(), vec![port.clone()]);
        assert_eq!(lock(&t.agent.inner().config).raw_ports.len(), 1);
        // Retried on the next change once the port is free.
        drop(taken);
        add(&t, &printer, false);
        let retried = t.agent.raw_ports();
        let retried = retried.iter().find(|p| p.id == port.id).unwrap();
        assert_eq!(retried.status, RawPortState::Listening);
    }

    #[tokio::test]
    async fn removing_a_port_stops_listening() {
        let (t, printer) = agent().await;
        let port = add(&t, &printer, false);
        drop(connect(port.port).await.unwrap());
        let mut events = t.agent.subscribe();
        t.agent.remove_raw_port(&port.id).unwrap();
        assert!(t.agent.raw_ports().is_empty());
        assert_eq!(
            events.try_recv().unwrap(),
            Event::RawPorts { ports: Vec::new() }
        );
        let closed = async {
            while connect(port.port).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        within(closed).await;
        let error = t.agent.remove_raw_port(&port.id).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn adding_validates_port_and_printer() {
        let (t, printer) = agent().await;
        let new = |port: u16, printer: &str| NewRawPort {
            port,
            printer: printer.to_owned(),
            lan: false,
        };
        let code = |result: Result<RawPort, AgentError>| result.unwrap_err().code;
        assert_eq!(
            code(t.agent.add_raw_port(new(0, &printer))),
            ErrorCode::BadRequest
        );
        let crate::ServiceStatus::Running { port: http, .. } = t.agent.service() else {
            panic!("the HTTP service is not running");
        };
        assert_eq!(
            code(t.agent.add_raw_port(new(http, &printer))),
            ErrorCode::BadRequest
        );
        assert_eq!(
            code(t.agent.add_raw_port(new(free_port(), "sys-000000000000"))),
            ErrorCode::PrinterNotFound
        );
        let port = add(&t, &printer, false);
        assert_eq!(
            code(t.agent.add_raw_port(new(port.port, &printer))),
            ErrorCode::BadRequest
        );
        assert_eq!(t.agent.raw_ports().len(), 1);
        assert!(is_raw_port_id(&port.id));
    }

    #[test]
    fn sanitize_drops_broken_and_duplicate_entries() {
        let entry = |id: &str, port: u16| RawPortConfig {
            id: id.to_owned(),
            port,
            printer: "sys-0123456789ab".to_owned(),
            lan: false,
        };
        let mut ports = vec![
            entry("raw-0123456789abcdef", 9100),
            entry("raw-0123456789abcdef", 9101),
            entry("raw-1123456789abcdef", 9100),
            entry("raw-2123456789abcdef", 0),
            entry("net-0123456789ab", 9102),
            entry("raw-3123456789abcdef", 9103),
        ];
        sanitize(&mut ports);
        assert_eq!(
            ports,
            vec![
                entry("raw-0123456789abcdef", 9100),
                entry("raw-3123456789abcdef", 9103)
            ]
        );
    }
}

//! The WebSocket connection to the relay: connect (TLS with the platform's
//! certificate verification), serve requests, detect dead connections and
//! reconnect with jittered exponential backoff.

use std::sync::{Arc, Weak};
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, USER_AGENT};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{self, Message};

use super::handler::{self, Context};
use super::{RelayStatus, RelayUrl, crypto};
use crate::agent::Inner;
use crate::error::{AgentError, ErrorCode};
use crate::tunnel::{self, Dispatcher};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// TLS and WebSocket handshakes.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// The relay pings every 25 s; silence this long means a dead connection.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// A connection that lived this long resets the backoff.
const STABLE_AFTER: Duration = Duration::from_secs(60);
/// Requests handled at once; more get `rate_limited` right away.
pub(super) const MAX_CONCURRENT: usize = 16;
/// Largest envelope the relay forwards.
pub(super) const MAX_ENVELOPE: usize = 24 * 1024 * 1024;
/// Close code of a connection replaced by a newer one of the same agent.
const CLOSE_REPLACED: u16 = 4000;

/// Any stream the WebSocket runs on.
trait Io: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

type Socket = WebSocketStream<Box<dyn Io>>;

/// relay → agent.
#[derive(Deserialize)]
struct Incoming {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    envelope: Option<Value>,
}

/// agent → relay.
#[derive(Serialize)]
struct Outgoing<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    id: &'a str,
    envelope: &'a Value,
}

fn response_frame(id: &str, envelope: &Value) -> String {
    // Serializing a `Value` cannot fail.
    serde_json::to_string(&Outgoing {
        kind: "response",
        id,
        envelope,
    })
    .unwrap_or_default()
}

/// Keeps the agent connected to the relay until aborted or the agent is
/// gone.
pub(super) async fn run(inner: Weak<Inner>, generation: u64, target: RelayUrl, secret: [u8; 32]) {
    let agent_id = crypto::agent_id(&secret);
    let mut tls: Option<Arc<rustls::ClientConfig>> = None;
    let mut backoff = MIN_BACKOFF;
    loop {
        let Some(agent) = inner.upgrade() else {
            return;
        };
        agent.set_relay_status(generation, RelayStatus::Connecting);
        let started = Instant::now();
        let error = match connect(&target, &secret, &mut tls).await {
            Ok(socket) => {
                tracing::info!(relay = %target.base(), agent_id = %agent_id, "connected to the relay");
                agent.set_relay_status(
                    generation,
                    RelayStatus::Connected {
                        agent_id: agent_id.clone(),
                    },
                );
                serve(socket, &agent, &agent_id).await
            }
            Err(error) => error,
        };
        if started.elapsed() >= STABLE_AFTER {
            backoff = MIN_BACKOFF;
        }
        tracing::warn!(
            relay = %target.base(),
            code = ?error.code,
            error = %error.message,
            "relay connection failed; retrying"
        );
        agent.set_relay_status(generation, RelayStatus::Failed { error });
        drop(agent);
        tokio::time::sleep(jitter(backoff)).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// A random delay between half of `backoff` and `backoff`.
fn jitter(backoff: Duration) -> Duration {
    let random = crate::ids::random_bytes::<2>().map_or(u16::MAX, u16::from_le_bytes);
    backoff.mul_f64(0.5 + f64::from(random) / f64::from(u16::MAX) / 2.0)
}

fn failed(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::ConnectFailed, message)
}

fn timed_out(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::ConnectTimeout, message)
}

async fn connect(
    target: &RelayUrl,
    secret: &[u8; 32],
    tls: &mut Option<Arc<rustls::ClientConfig>>,
) -> Result<Socket, AgentError> {
    let tcp = tokio::time::timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect((target.host.as_str(), target.port)),
    )
    .await
    .map_err(|_| timed_out(format!("cannot reach the relay {}", target.authority())))?
    .map_err(|err| {
        failed(format!(
            "cannot reach the relay {}: {err}",
            target.authority()
        ))
    })?;
    // Best effort: requests are small and latency matters.
    let _ = tcp.set_nodelay(true);
    let stream: Box<dyn Io> = if target.tls {
        let config = match tls {
            Some(config) => Arc::clone(config),
            None => {
                let config = tokio::task::spawn_blocking(tls_config)
                    .await
                    .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))??;
                tls.insert(config).clone()
            }
        };
        let name = ServerName::try_from(target.host.clone())
            .map_err(|_| failed(format!("invalid relay host {}", target.host)))?;
        let connector = tokio_rustls::TlsConnector::from(config);
        let stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, connector.connect(name, tcp))
            .await
            .map_err(|_| timed_out("the TLS handshake with the relay timed out"))?
            .map_err(|err| failed(format!("TLS with the relay failed: {err}")))?;
        Box::new(stream)
    } else {
        Box::new(tcp)
    };
    let mut request = target
        .agent_endpoint()
        .into_client_request()
        .map_err(|err| failed(format!("invalid relay URL: {err}")))?;
    let authorization = HeaderValue::try_from(format!("Bearer {}", crypto::b64u(secret)))
        .map_err(|_| AgentError::new(ErrorCode::Internal, "invalid relay secret"))?;
    request.headers_mut().insert(AUTHORIZATION, authorization);
    if let Ok(agent) = HeaderValue::try_from(format!("{}/{}", crate::SERVICE_NAME, crate::VERSION))
    {
        request.headers_mut().insert(USER_AGENT, agent);
    }
    let config = WebSocketConfig::default()
        // Room for the frame around the largest envelope.
        .max_message_size(Some(MAX_ENVELOPE + 64 * 1024))
        .max_frame_size(Some(MAX_ENVELOPE + 64 * 1024));
    let (socket, _) = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        tokio_tungstenite::client_async_with_config(request, stream, Some(config)),
    )
    .await
    .map_err(|_| timed_out("the relay did not accept the connection in time"))?
    .map_err(|err| match err {
        tungstenite::Error::Http(response) => failed(format!(
            "the relay refused the connection (HTTP {})",
            response.status()
        )),
        other => failed(format!("the relay connection failed: {other}")),
    })?;
    Ok(socket)
}

/// rustls with the platform's certificate verification. Loading the
/// platform roots may block.
fn tls_config() -> Result<Arc<rustls::ClientConfig>, AgentError> {
    let provider = Arc::new(crate::ipp::tls::ring_provider());
    let verifier = rustls_platform_verifier::Verifier::new(Arc::clone(&provider))
        .map_err(|err| failed(format!("cannot load the system certificates: {err}")))?;
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| AgentError::new(ErrorCode::Internal, err.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Offloaded(verifier)))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// Runs the platform verifier off the async worker (it may ask the OS,
/// which can go to the network for revocation) where the runtime allows
/// blocking in place.
#[derive(Debug)]
struct Offloaded(rustls_platform_verifier::Verifier);

impl ServerCertVerifier for Offloaded {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let verify = || {
            self.0
                .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
        };
        let multi_thread = tokio::runtime::Handle::try_current().is_ok_and(|handle| {
            handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        });
        if multi_thread {
            tokio::task::block_in_place(verify)
        } else {
            verify()
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

/// Serves one connection until it ends; returns why.
async fn serve(mut socket: Socket, inner: &Arc<Inner>, agent_id: &str) -> AgentError {
    // Event streams are not reachable over the relay; the sender only has
    // to outlive the router.
    let (_shutdown, shutdown_rx) = watch::channel(false);
    let router = crate::http::router(Arc::clone(inner), shutdown_rx, None);
    let context = Arc::new(Context {
        inner: Arc::clone(inner),
        dispatcher: Dispatcher::new(router, &tunnel::RELAY),
        agent_id: agent_id.to_owned(),
    });
    // Dropping the set when the connection ends cancels requests still
    // running, like a dropped HTTP connection does.
    let mut tasks: JoinSet<(String, Value)> = JoinSet::new();
    let mut deadline = Instant::now() + IDLE_TIMEOUT;
    loop {
        tokio::select! {
            frame = tokio::time::timeout_at(deadline, socket.next()) => {
                let message = match frame {
                    Err(_) => {
                        return timed_out(format!(
                            "no message from the relay for {} s",
                            IDLE_TIMEOUT.as_secs()
                        ));
                    }
                    Ok(None) => return failed("the relay closed the connection"),
                    Ok(Some(Err(err))) => return failed(format!("the relay connection failed: {err}")),
                    Ok(Some(Ok(message))) => message,
                };
                deadline = Instant::now() + IDLE_TIMEOUT;
                match message {
                    Message::Text(text) => {
                        let Some((id, envelope)) = parse(text.as_str()) else {
                            continue;
                        };
                        if tasks.len() >= MAX_CONCURRENT {
                            let busy = handler::plain_error(&AgentError::new(
                                ErrorCode::RateLimited,
                                "the agent is busy; try again shortly",
                            ));
                            if let Err(error) = send(&mut socket, response_frame(&id, &busy)).await {
                                return error;
                            }
                            continue;
                        }
                        let context = Arc::clone(&context);
                        tasks.spawn(async move {
                            let reply = handler::handle(&context, envelope).await;
                            (id, reply)
                        });
                    }
                    Message::Close(frame) => {
                        return match frame {
                            Some(frame) if frame.code == CloseCode::from(CLOSE_REPLACED) => failed(
                                "another connection with this agent's relay identity replaced this one",
                            ),
                            _ => failed("the relay closed the connection"),
                        };
                    }
                    // tungstenite answers pings itself; binary frames are not
                    // part of the protocol.
                    Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                }
            }
            Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                match joined {
                    Ok((id, reply)) => {
                        if let Err(error) = send(&mut socket, response_frame(&id, &reply)).await {
                            return error;
                        }
                    }
                    Err(err) => tracing::error!(error = %err, "a relay request failed"),
                }
            }
        }
    }
}

/// The relay request id and envelope of a `request` frame; other frame
/// types are ignored.
fn parse(text: &str) -> Option<(String, Value)> {
    let incoming: Incoming = match serde_json::from_str(text) {
        Ok(incoming) => incoming,
        Err(err) => {
            tracing::debug!(error = %err, "ignored a malformed relay frame");
            return None;
        }
    };
    if incoming.kind != "request" {
        return None;
    }
    match (incoming.id, incoming.envelope) {
        (Some(id), Some(envelope)) => Some((id, envelope)),
        _ => {
            tracing::debug!("ignored a relay request without id or envelope");
            None
        }
    }
}

async fn send(socket: &mut Socket, text: String) -> Result<(), AgentError> {
    match tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::text(text))).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(failed(format!("the relay connection failed: {err}"))),
        Err(_) => Err(timed_out("sending to the relay timed out")),
    }
}

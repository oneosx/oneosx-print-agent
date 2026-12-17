//! Routes: client envelopes, the agent WebSocket, health and the phone page.

use std::borrow::Cow;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequest, Path, Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    ACCESS_CONTROL_MAX_AGE, AUTHORIZATION, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_SECURITY_POLICY,
    CONTENT_TYPE, ORIGIN, REFERRER_POLICY, VARY, WWW_AUTHENTICATE, X_CONTENT_TYPE_OPTIONS,
    X_FRAME_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::value::RawValue;
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior};

use crate::assets;
use crate::hub::{AgentConn, Hub, StartError};
use crate::limit::{Rate, RateLimiter};
use crate::protocol::{agent_id_from_secret, is_agent_id};

/// Largest client envelope and agent response envelope.
pub const MAX_ENVELOPE_BYTES: usize = 24 * 1024 * 1024;
/// Largest WebSocket message: an envelope plus the frame around it.
const MAX_FRAME_BYTES: usize = MAX_ENVELOPE_BYTES + 4096;
/// Bodies of every other route (none expects one).
const MAX_OTHER_BODY_BYTES: usize = 4096;
/// Close code telling an agent that a newer connection replaced it.
pub const CLOSE_REPLACED: u16 = 4000;
/// How long a closing handshake may take.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

const NAME: &str = "oneosx-print-relay";
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Restrictive policy for the phone page: own scripts and styles only,
/// images from picked files, requests to this relay only.
const PAGE_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
    img-src 'self' data: blob:; media-src 'self' blob:; worker-src 'self' blob:; \
    connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'; \
    frame-ancestors 'none'";

/// Timeouts and limits.
#[derive(Debug, Clone)]
pub struct Settings {
    /// How long a client waits for the agent's answer.
    pub request_timeout: Duration,
    /// WebSocket ping interval towards agents.
    pub ping_interval: Duration,
    /// An agent connection without any frame for this long is dead.
    pub idle_timeout: Duration,
    /// Requests waiting for one agent at a time.
    pub max_pending: usize,
    /// Client requests per IP address.
    pub client_rate: Rate,
    /// Agent WebSocket connects per IP address.
    pub connect_rate: Rate,
    /// Take the client address from the last `X-Forwarded-For` entry.
    pub trust_proxy: bool,
}

impl Settings {
    pub fn new(trust_proxy: bool) -> Self {
        Self {
            request_timeout: Duration::from_secs(60),
            ping_interval: Duration::from_secs(25),
            idle_timeout: Duration::from_secs(60),
            max_pending: 64,
            client_rate: Rate {
                per_second: 30.0,
                burst: 60.0,
            },
            // Agents reconnect with a backoff from 1 s; this leaves room for
            // a few agents behind one address restarting together.
            connect_rate: Rate {
                per_second: 0.2,
                burst: 10.0,
            },
            trust_proxy,
        }
    }
}

/// Shared by every route and agent connection.
#[derive(Clone)]
pub struct AppState(Arc<Shared>);

pub struct Shared {
    pub hub: Hub,
    settings: Settings,
    clients: RateLimiter,
    connects: RateLimiter,
    shutdown: watch::Sender<bool>,
}

impl AppState {
    pub fn new(settings: Settings) -> Self {
        Self(Arc::new(Shared {
            hub: Hub::default(),
            clients: RateLimiter::new(settings.client_rate),
            connects: RateLimiter::new(settings.connect_rate),
            settings,
            shutdown: watch::Sender::new(false),
        }))
    }

    /// Closes every agent connection (close code 1001).
    pub fn shut_down(&self) {
        self.0.shutdown.send_replace(true);
    }
}

impl std::ops::Deref for AppState {
    type Target = Shared;

    fn deref(&self) -> &Shared {
        &self.0
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route(
            "/v1/agents/{agent}",
            post(forward)
                .options(preflight_post)
                .layer(DefaultBodyLimit::max(MAX_ENVELOPE_BYTES)),
        )
        .route("/v1/health", get(health).options(preflight_get))
        .layer(middleware::from_fn(cors))
        .route("/v1/agent", get(agent_socket))
        .route("/m", get(mobile_page))
        .route("/m/", get(mobile_page))
        .route("/assets/{file}", get(asset))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(DefaultBodyLimit::max(MAX_OTHER_BODY_BYTES))
        .with_state(state)
}

/// A relay error, rendered like the agent's: `{"error": {"code", "message"}}`.
#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: &'static str,
}

impl ApiError {
    const fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
        }
    }

    const fn bad_request(message: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", message)
    }

    const fn offline() -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "relay_offline",
            "the agent is not connected to the relay",
        )
    }

    const fn timeout() -> Self {
        Self::new(
            StatusCode::GATEWAY_TIMEOUT,
            "relay_timeout",
            "the agent did not answer in time",
        )
    }

    const fn too_large() -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "the request is too large",
        )
    }

    const fn rate_limited(message: &'static str) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = serde_json::json!({
            "error": { "code": self.code, "message": self.message }
        });
        (self.status, [(CACHE_CONTROL, "no-store")], axum::Json(body)).into_response()
    }
}

/// `POST /v1/agents/{agentId}`: forwards the envelope to the agent and
/// answers with its response envelope.
async fn forward(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    agent: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    match forward_envelope(&state, peer, agent, request).await {
        Ok(envelope) => (
            [
                (CONTENT_TYPE, "application/json"),
                (CACHE_CONTROL, "no-store"),
            ],
            envelope,
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

async fn forward_envelope(
    state: &AppState,
    peer: SocketAddr,
    agent: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<Bytes, ApiError> {
    let settings = &state.settings;
    let ip = client_ip(peer, request.headers(), settings.trust_proxy);
    if !state.clients.allow(ip) {
        return Err(ApiError::rate_limited(
            "too many requests from this address",
        ));
    }
    let agent = match agent {
        Ok(Path(agent)) if is_agent_id(&agent) => agent,
        _ => return Err(ApiError::bad_request("invalid agent id")),
    };
    if content_length(request.headers()).is_some_and(|length| length > MAX_ENVELOPE_BYTES) {
        return Err(ApiError::too_large());
    }
    let conn = state.hub.get(&agent).ok_or(ApiError::offline())?;
    let (pending, answer) = conn.start(settings.max_pending).map_err(|err| match err {
        StartError::Offline => ApiError::offline(),
        StartError::Busy => ApiError::rate_limited("too many pending requests for this agent"),
    })?;
    let body = Bytes::from_request(request, &())
        .await
        .map_err(|rejection| {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError::too_large()
            } else {
                ApiError::bad_request("cannot read the request body")
            }
        })?;
    let envelope = std::str::from_utf8(&body)
        .ok()
        .filter(|text| is_json_object(text))
        .ok_or(ApiError::bad_request("the body must be a JSON object"))?;

    let deadline = Instant::now() + settings.request_timeout;
    let frame = request_frame(pending.id(), envelope);
    drop(body);
    match tokio::time::timeout_at(deadline, conn.send(frame)).await {
        Ok(true) => {}
        Ok(false) => return Err(ApiError::offline()),
        Err(_) => return Err(ApiError::timeout()),
    }
    match tokio::time::timeout_at(deadline, answer).await {
        Ok(Ok(envelope)) => Ok(envelope),
        // The connection closed or was replaced before the answer.
        Ok(Err(_)) => {
            tracing::debug!(agent = %conn.agent_id, "agent disconnected during a request");
            Err(ApiError::offline())
        }
        Err(_) => {
            tracing::debug!(agent = %conn.agent_id, "agent did not answer in time");
            Err(ApiError::timeout())
        }
    }
}

fn content_length(headers: &HeaderMap) -> Option<usize> {
    headers
        .get(CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse::<usize>()
        .ok()
}

/// Whether `text` is one JSON object (validated without building it).
fn is_json_object(text: &str) -> bool {
    text.trim_start().starts_with('{') && serde_json::from_str::<IgnoredAny>(text).is_ok()
}

/// `{"type":"request","id":"<id>","envelope":<envelope>}`, with the
/// envelope's JSON copied as is.
fn request_frame(id: u64, envelope: &str) -> String {
    const HEAD: &str = r#"{"type":"request","id":""#;
    const MIDDLE: &str = r#"","envelope":"#;
    let id = id.to_string();
    let mut frame =
        String::with_capacity(HEAD.len() + id.len() + MIDDLE.len() + envelope.len() + 1);
    frame.push_str(HEAD);
    frame.push_str(&id);
    frame.push_str(MIDDLE);
    frame.push_str(envelope);
    frame.push('}');
    frame
}

/// The address to rate-limit: the connecting peer, or with `trust_proxy`
/// the address the reverse proxy appended to `X-Forwarded-For`.
pub(crate) fn client_ip(peer: SocketAddr, headers: &HeaderMap, trust_proxy: bool) -> IpAddr {
    if trust_proxy
        && let Some(ip) = headers
            .get_all("x-forwarded-for")
            .iter()
            .next_back()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.rsplit(',').next())
            .and_then(|last| last.trim().parse::<IpAddr>().ok())
    {
        return ip;
    }
    peer.ip()
}

/// `GET /v1/agent`: an agent's WebSocket, authenticated by its relay secret.
async fn agent_socket(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let ip = client_ip(peer, &headers, state.settings.trust_proxy);
    if !state.connects.allow(ip) {
        return ApiError::rate_limited("too many connections from this address").into_response();
    }
    let agent_id = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .and_then(|secret| agent_id_from_secret(secret.trim()));
    let Some(agent_id) = agent_id else {
        let mut response = ApiError::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "a valid relay secret is required",
        )
        .into_response();
        response
            .headers_mut()
            .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return response;
    };
    let Ok(upgrade) = upgrade else {
        return ApiError::bad_request("expected a WebSocket upgrade").into_response();
    };
    upgrade
        .max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_FRAME_BYTES)
        .on_upgrade(move |socket| run_agent(state, socket, agent_id, ip))
}

/// Serves one agent connection until it closes, goes idle, is replaced or
/// the relay shuts down.
async fn run_agent(state: AppState, mut socket: WebSocket, agent_id: String, ip: IpAddr) {
    let (conn, mut frames) = state.hub.register(&agent_id);
    tracing::info!(agent = %agent_id, client = %ip, "agent connected");
    let settings = &state.settings;
    let mut shutdown = state.shutdown.subscribe();
    let mut ping = tokio::time::interval_at(
        Instant::now() + settings.ping_interval,
        settings.ping_interval,
    );
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_seen = Instant::now();
    let write_timeout = settings.request_timeout;
    let (reason, close) = loop {
        tokio::select! {
            frame = frames.recv() => {
                // The connection holds the sender, so this never ends.
                let Some(frame) = frame else { break ("closed", None) };
                if !send(&mut socket, Message::Text(frame.into()), write_timeout).await {
                    break ("write failed", None);
                }
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(message)) => {
                    last_seen = Instant::now();
                    match message {
                        Message::Text(text) => handle_agent_frame(&conn, text),
                        Message::Close(_) => break ("closed by the agent", None),
                        _ => {}
                    }
                }
                Some(Err(err)) => {
                    tracing::debug!(agent = %agent_id, error = %err, "agent connection failed");
                    break ("read failed", None);
                }
                None => break ("closed by the agent", None),
            },
            _ = ping.tick() => {
                if !send(&mut socket, Message::Ping(Bytes::new()), write_timeout).await {
                    break ("write failed", None);
                }
            }
            () = tokio::time::sleep_until(last_seen + settings.idle_timeout) => {
                break ("idle", Some(close_frame(close_code::AWAY, "idle")));
            }
            () = conn.replaced.notified() => {
                break ("replaced", Some(close_frame(CLOSE_REPLACED, "replaced")));
            }
            () = async { _ = shutdown.wait_for(|stop| *stop).await; } => {
                break ("shutting down", Some(close_frame(close_code::AWAY, "shutting down")));
            }
        }
    };
    // Fail pending requests now; stay registered until the close frame is
    // out, so a shutting-down relay can wait for it.
    conn.close();
    if let Some(frame) = close {
        send(&mut socket, Message::Close(Some(frame)), CLOSE_TIMEOUT).await;
    }
    state.hub.unregister(&conn);
    tracing::info!(agent = %agent_id, reason, "agent disconnected");
}

fn close_frame(code: u16, reason: &'static str) -> CloseFrame {
    CloseFrame {
        code,
        reason: Utf8Bytes::from_static(reason),
    }
}

async fn send(socket: &mut WebSocket, message: Message, timeout: Duration) -> bool {
    matches!(
        tokio::time::timeout(timeout, socket.send(message)).await,
        Ok(Ok(()))
    )
}

/// An agent → relay frame. Only `response` frames are used.
#[derive(Deserialize)]
struct AgentFrame<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow, default)]
    id: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    envelope: Option<&'a RawValue>,
}

/// Delivers a `response` frame's envelope to the waiting client, without
/// copying it. Unknown types are ignored, as the protocol requires.
fn handle_agent_frame(conn: &AgentConn, text: Utf8Bytes) {
    let frame: AgentFrame<'_> = match serde_json::from_str(text.as_str()) {
        Ok(frame) => frame,
        Err(_) => {
            tracing::debug!(agent = %conn.agent_id, "ignoring a malformed frame");
            return;
        }
    };
    if frame.kind != "response" {
        return;
    }
    let (Some(id), Some(envelope)) = (frame.id, frame.envelope) else {
        tracing::debug!(agent = %conn.agent_id, "ignoring a response without id or envelope");
        return;
    };
    let Ok(id) = id.parse::<u64>() else {
        return;
    };
    let envelope = envelope.get();
    if !envelope.starts_with('{') {
        tracing::debug!(agent = %conn.agent_id, "ignoring a response whose envelope is not an object");
        return;
    }
    // `envelope` borrows from `text`: slice the same bytes out of it.
    let start = (envelope.as_ptr() as usize).wrapping_sub(text.as_str().as_ptr() as usize);
    let range = start..start + envelope.len();
    let whole = Bytes::from(text);
    if range.end <= whole.len() {
        conn.deliver(id, whole.slice(range));
    }
}

async fn cors(request: Request, next: Next) -> Response {
    let origin = request.headers().get(ORIGIN).cloned();
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.append(VARY, HeaderValue::from_static("origin"));
    if let Some(origin) = origin {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    response
}

async fn preflight_post() -> Response {
    preflight("POST, OPTIONS")
}

async fn preflight_get() -> Response {
    preflight("GET, OPTIONS")
}

fn preflight(methods: &'static str) -> Response {
    (
        StatusCode::NO_CONTENT,
        [
            (ACCESS_CONTROL_ALLOW_METHODS, methods),
            (ACCESS_CONTROL_ALLOW_HEADERS, "content-type"),
            (ACCESS_CONTROL_MAX_AGE, "600"),
        ],
    )
        .into_response()
}

async fn health() -> Response {
    (
        [(CACHE_CONTROL, "no-store")],
        axum::Json(serde_json::json!({ "name": NAME, "version": VERSION })),
    )
        .into_response()
}

async fn mobile_page() -> Response {
    static_file("mobile.html", "no-cache")
}

async fn asset(file: Result<Path<String>, PathRejection>) -> Response {
    let Ok(Path(file)) = file else {
        return not_found().await;
    };
    // One plain path segment only: no traversal, no hidden files.
    if file.is_empty() || file.starts_with('.') || file.contains(['/', '\\']) {
        return not_found().await;
    }
    static_file(
        &format!("assets/{file}"),
        "public, max-age=31536000, immutable",
    )
}

fn static_file(path: &str, cache: &'static str) -> Response {
    let Some(bytes) = assets::get(path) else {
        return ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such file").into_response();
    };
    let mut response = (
        [
            (CONTENT_TYPE, assets::mime(path)),
            (CACHE_CONTROL, cache),
            (X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (REFERRER_POLICY, "no-referrer"),
        ],
        bytes,
    )
        .into_response();
    if path.ends_with(".html") {
        let headers = response.headers_mut();
        headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(PAGE_CSP));
        headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    }
    response
}

async fn not_found() -> Response {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such endpoint").into_response()
}

async fn method_not_allowed() -> Response {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "bad_request",
        "method not allowed",
    )
    .into_response()
}

//! The admin API and UI under `/admin/`, merged into the agent's listener.
//!
//! Authentication: a session cookie (`oneosx_admin`) from setup or login.
//! Every POST also needs `X-Oneosx-Admin: 1`: a cross-site page cannot send
//! that header without a CORS preflight, and these routes answer no CORS,
//! so the browser never lets one through. The cookie is `SameSite=Strict`
//! and host-only, so a page on another (or a rebound) host name never
//! carries it.

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::rejection::PathRejection;
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, Path, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, COOKIE, LOCATION,
    REFERRER_POLICY, SET_COOKIE, X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::sse::{self, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use oneosx_print_agent::error::{AgentError, ErrorCode};
use oneosx_print_agent::logging::{LogLine, LogTail};
use oneosx_print_agent::{Agent, Event};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::auth::{Admin, SESSION_TTL};
use crate::{assets, commands};

pub const COOKIE_NAME: &str = "oneosx_admin";
pub const CSRF_HEADER: HeaderName = HeaderName::from_static("x-oneosx-admin");
/// Admin requests are small JSON documents.
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Except commands that carry print content (`submit_job`, `preview_job`,
/// `finish_design`): same as the agent's `POST /api/v1/jobs`
/// (`MAX_JOB_BODY_BYTES` in `crates/agent/src/http.rs`).
const MAX_INVOKE_BODY_BYTES: usize = 48 * 1024 * 1024;
const SSE_KEEPALIVE: Duration = Duration::from_secs(15);
/// How often an idle event stream checks that its session still exists.
const SESSION_CHECK: Duration = Duration::from_secs(30);
/// The admin UI runs only its own bundled code and talks to this origin.
const UI_CSP: &str = "default-src 'self'; img-src 'self' data:; style-src 'self'; \
     connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'; \
     frame-ancestors 'none'";

#[derive(Clone)]
pub struct AdminState {
    pub agent: Agent,
    pub admin: Arc<Admin>,
    pub logs: LogTail,
}

pub fn router(state: AdminState) -> Router {
    Router::new()
        .route("/", get(to_admin))
        .route("/admin", get(to_admin))
        .route("/admin/", get(index))
        .route("/admin/assets/{file}", get(asset))
        .route("/admin/api/session", get(session))
        .route("/admin/api/setup", post(setup))
        .route("/admin/api/login", post(login))
        .route("/admin/api/logout", post(logout))
        .route(
            "/admin/api/invoke/{command}",
            post(invoke).layer(DefaultBodyLimit::max(MAX_INVOKE_BODY_BYTES)),
        )
        .route("/admin/api/jobs/{id}/output", get(job_output))
        .route("/admin/api/events", get(events))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

/// An [`AgentError`] rendered as `{"error": {"code", "message"}}` with the
/// agent's status mapping.
struct ApiError(AgentError);

impl From<AgentError> for ApiError {
    fn from(err: AgentError) -> Self {
        Self(err)
    }
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    error: &'a AgentError,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.0.code.http_status(),
            [(CACHE_CONTROL, "no-store")],
            Json(ErrorBody { error: &self.0 }),
        )
            .into_response()
    }
}

fn bad_request(message: impl Into<String>) -> ApiError {
    ApiError(AgentError::new(ErrorCode::BadRequest, message))
}

fn unauthorized() -> ApiError {
    ApiError(AgentError::new(
        ErrorCode::Unauthorized,
        "not signed in, or the session expired",
    ))
}

fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError(AgentError::new(ErrorCode::Internal, err.to_string()))
}

/// The TCP peer, for the failed-attempt limit.
struct Peer(Option<IpAddr>);

impl<S: Send + Sync> FromRequestParts<S> for Peer {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        Ok(Self(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(addr)| addr.ip().to_canonical()),
        ))
    }
}

/// The session token of the request's cookie, if any.
fn cookie_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            (name == COOKIE_NAME && !value.is_empty()).then_some(value)
        })
}

/// The live session of the request, extended by this use.
fn session_token<'a>(state: &AdminState, headers: &'a HeaderMap) -> Option<&'a str> {
    cookie_token(headers).filter(|token| state.admin.session_valid(token, true))
}

fn require_csrf_header(headers: &HeaderMap) -> Result<(), ApiError> {
    match headers.get(CSRF_HEADER) {
        Some(value) if value == "1" => Ok(()),
        _ => Err(bad_request("the X-Oneosx-Admin: 1 header is required")),
    }
}

fn session_cookie(state: &AdminState, token: &str) -> HeaderValue {
    cookie(state, token, SESSION_TTL.as_secs())
}

fn cookie(state: &AdminState, token: &str, max_age: u64) -> HeaderValue {
    let secure = if state.admin.secure_cookie {
        "; Secure"
    } else {
        ""
    };
    let value = format!(
        "{COOKIE_NAME}={token}; Path=/admin; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"
    );
    // Tokens are hex, so the value is always a valid header.
    HeaderValue::from_str(&value).unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// A JSON body; an empty body reads as `{}`.
fn json_body<T: DeserializeOwned>(body: &Bytes) -> Result<T, ApiError> {
    let body: &[u8] = if body.is_empty() { b"{}" } else { body };
    serde_json::from_slice(body).map_err(|err| bad_request(err.to_string()))
}

async fn blocking<T: Send + 'static>(
    call: impl FnOnce() -> Result<T, AgentError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(call)
        .await
        .map_err(internal)?
        .map_err(ApiError)
}

fn signed_in(state: &AdminState, token: &str) -> Response {
    (
        StatusCode::NO_CONTENT,
        [
            (SET_COOKIE, session_cookie(state, token)),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
    )
        .into_response()
}

async fn to_admin() -> Response {
    (StatusCode::FOUND, [(LOCATION, "/admin/")]).into_response()
}

async fn index() -> Response {
    ui_file("index.html", "no-cache")
}

async fn asset(file: Result<Path<String>, PathRejection>) -> Response {
    let Ok(Path(file)) = file else {
        return not_found();
    };
    // One plain path segment only: no traversal, no hidden files.
    if file.is_empty() || file.starts_with('.') || file.contains(['/', '\\']) {
        return not_found();
    }
    ui_file(
        &format!("assets/{file}"),
        "public, max-age=31536000, immutable",
    )
}

fn ui_file(path: &str, cache: &'static str) -> Response {
    let Some(bytes) = assets::get(path) else {
        return not_found();
    };
    (
        [
            (CONTENT_TYPE, HeaderValue::from_static(assets::mime(path))),
            (CACHE_CONTROL, HeaderValue::from_static(cache)),
            (CONTENT_SECURITY_POLICY, HeaderValue::from_static(UI_CSP)),
            (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
            (X_FRAME_OPTIONS, HeaderValue::from_static("DENY")),
            (REFERRER_POLICY, HeaderValue::from_static("no-referrer")),
        ],
        Body::from(bytes),
    )
        .into_response()
}

fn not_found() -> Response {
    ApiError(AgentError::new(ErrorCode::NotFound, "no such file")).into_response()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionState {
    authenticated: bool,
    setup_required: bool,
}

async fn session(State(state): State<AdminState>, headers: HeaderMap) -> Response {
    let token = session_token(&state, &headers);
    let body = Json(SessionState {
        authenticated: token.is_some(),
        setup_required: state.admin.setup_required(),
    });
    let mut response = ([(CACHE_CONTROL, "no-store")], body).into_response();
    if let Some(token) = token {
        response
            .headers_mut()
            .insert(SET_COOKIE, session_cookie(&state, token));
    }
    response
}

#[derive(Deserialize)]
struct SetupBody {
    code: String,
    password: String,
}

async fn setup(
    State(state): State<AdminState>,
    Peer(peer): Peer,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_csrf_header(&headers)?;
    let SetupBody { code, password } = json_body(&body)?;
    let admin = Arc::clone(&state.admin);
    let token = blocking(move || admin.setup(peer, code.trim(), &password)).await?;
    Ok(signed_in(&state, &token))
}

#[derive(Deserialize)]
struct LoginBody {
    password: String,
}

async fn login(
    State(state): State<AdminState>,
    Peer(peer): Peer,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_csrf_header(&headers)?;
    let LoginBody { password } = json_body(&body)?;
    let admin = Arc::clone(&state.admin);
    let token = blocking(move || admin.login(peer, &password)).await?;
    Ok(signed_in(&state, &token))
}

async fn logout(State(state): State<AdminState>, headers: HeaderMap) -> Result<Response, ApiError> {
    require_csrf_header(&headers)?;
    if let Some(token) = cookie_token(&headers) {
        state.admin.logout(token);
    }
    Ok((
        StatusCode::NO_CONTENT,
        [
            (SET_COOKIE, cookie(&state, "", 0)),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
    )
        .into_response())
}

async fn invoke(
    State(state): State<AdminState>,
    Peer(peer): Peer,
    command: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_csrf_header(&headers)?;
    let token = session_token(&state, &headers).ok_or_else(unauthorized)?;
    let Path(command) =
        command.map_err(|_| ApiError(AgentError::new(ErrorCode::NotFound, "no such command")))?;
    let args = json_body(&body)?;
    let result = commands::invoke(&state, peer, token, &command, args).await?;
    Ok((
        [
            (SET_COOKIE, session_cookie(&state, token)),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        Json(result),
    )
        .into_response())
}

/// What a job sent to its printer, as a download (`saveJobOutput` in
/// `ui/src/api.ts`; the desktop saves it through a dialog instead). A plain
/// GET so a link can start it: the session cookie authenticates, and being
/// `SameSite=Strict` it never comes with another site's request.
async fn job_output(
    State(state): State<AdminState>,
    headers: HeaderMap,
    id: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let token = session_token(&state, &headers).ok_or_else(unauthorized)?;
    let Path(id) =
        id.map_err(|_| ApiError(AgentError::new(ErrorCode::JobNotFound, "no such job")))?;
    let (info, bytes) = state.agent.job_output(&id, None)?;
    // Job ids are `job_` + Crockford base32, safe inside the quotes.
    let disposition = format!(
        "attachment; filename=\"{id}.{}\"",
        info.kind.extension(&bytes)
    );
    let disposition = HeaderValue::from_str(&disposition).map_err(internal)?;
    Ok((
        [
            (
                CONTENT_TYPE,
                HeaderValue::from_static(info.kind.mime(&bytes)),
            ),
            (CONTENT_DISPOSITION, disposition),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
            (SET_COOKIE, session_cookie(&state, token)),
        ],
        Body::from(Bytes::from_owner(bytes)),
    )
        .into_response())
}

/// One `/admin/api/events` stream: agent events and log lines, named like
/// the Tauri events (`agent-event`, `log`). Ends when the session does.
struct EventFeed {
    admin: Arc<Admin>,
    token: String,
    events: broadcast::Receiver<Event>,
    logs: broadcast::Receiver<LogLine>,
    check: tokio::time::Interval,
}

impl EventFeed {
    async fn next(mut self) -> Option<(Result<sse::Event, Infallible>, Self)> {
        loop {
            let event = tokio::select! {
                _ = self.check.tick() => None,
                received = self.events.recv() => match received {
                    Ok(event) => sse_event("agent-event", &event),
                    // The UI reloads full lists on the next event of each
                    // kind; a lagging stream only drops intermediate states.
                    Err(broadcast::error::RecvError::Lagged(_)) => None,
                    Err(broadcast::error::RecvError::Closed) => return None,
                },
                received = self.logs.recv() => match received {
                    Ok(line) => sse_event("log", &line),
                    Err(broadcast::error::RecvError::Lagged(_)) => None,
                    Err(broadcast::error::RecvError::Closed) => return None,
                },
            };
            if !self.admin.session_valid(&self.token, false) {
                return None;
            }
            if let Some(event) = event {
                return Some((Ok(event), self));
            }
        }
    }
}

/// Never logs: a failure here must not feed back into the log stream.
fn sse_event(name: &str, data: &impl Serialize) -> Option<sse::Event> {
    serde_json::to_string(data)
        .ok()
        .map(|json| sse::Event::default().event(name).data(json))
}

async fn events(State(state): State<AdminState>, headers: HeaderMap) -> Result<Response, ApiError> {
    let token = session_token(&state, &headers).ok_or_else(unauthorized)?;
    let mut check = tokio::time::interval(SESSION_CHECK);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let feed = EventFeed {
        admin: Arc::clone(&state.admin),
        token: token.to_owned(),
        events: state.agent.subscribe(),
        logs: state.logs.subscribe(),
        check,
    };
    let sse = Sse::new(futures_util::stream::unfold(feed, EventFeed::next))
        .keep_alive(KeepAlive::new().interval(SSE_KEEPALIVE).text("keepalive"));
    Ok(([(CACHE_CONTROL, "no-store")], sse).into_response())
}

#[cfg(test)]
mod tests;

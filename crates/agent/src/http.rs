//! Network-facing HTTP API under `/api/v1`, plus the static phone page.

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::rejection::PathRejection;
use axum::extract::{
    ConnectInfo, DefaultBodyLimit, FromRequest, FromRequestParts, Path, Request, State,
};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    ACCESS_CONTROL_MAX_AGE, ACCESS_CONTROL_REQUEST_METHOD, CACHE_CONTROL, CONTENT_DISPOSITION,
    CONTENT_TYPE, LOCATION, ORIGIN, VARY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{self, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};

use crate::access::{Device, normalize_origin};
use crate::agent::Inner;
use crate::error::{AgentError, ErrorCode};
use crate::events::Event;
use crate::job::{JobContent, JobRecord, JobRequest, JobState, Source};
use crate::model::{Capabilities, PrintOptions};
use crate::printers::{self, Printer};

/// Request bodies above this size are refused with 413.
pub(crate) const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// `POST /jobs` accepts base64 document payloads up to 48 MiB.
pub(crate) const MAX_JOB_BODY_BYTES: usize = 48 * 1024 * 1024;
const DEFAULT_WAIT: Duration = Duration::from_millis(30_000);
const WAIT_RANGE_MS: std::ops::RangeInclusive<u64> = 1_000..=120_000;
const SSE_KEEPALIVE: Duration = Duration::from_secs(15);
const ACCESS_CONTROL_ALLOW_PRIVATE_NETWORK: HeaderName =
    HeaderName::from_static("access-control-allow-private-network");

#[derive(Clone)]
struct AppState {
    inner: Arc<Inner>,
    /// Becomes `true` when this listener shuts down; ends event streams.
    shutdown: watch::Receiver<bool>,
}

/// The agent API and the phone page. `extra` (headless server: the admin
/// API and UI) is merged in after them, untouched by their CORS and body
/// limit layers, and owns `/`.
pub(crate) fn router(
    inner: Arc<Inner>,
    shutdown: watch::Receiver<bool>,
    extra: Option<Router>,
) -> Router {
    let state = AppState { inner, shutdown };
    let mut router = Router::new()
        .route("/api/v1/health", get(health))
        .route("/api/v1/authorize", post(authorize))
        .route("/api/v1/pair", post(pair))
        .route("/api/v1/printers", get(list_printers))
        .route(
            "/api/v1/printers/{id}/capabilities",
            get(printer_capabilities),
        )
        .route(
            "/api/v1/jobs",
            get(list_jobs)
                .post(create_job)
                .layer(DefaultBodyLimit::max(MAX_JOB_BODY_BYTES)),
        )
        .route("/api/v1/jobs/{id}", get(get_job).delete(cancel_job))
        .route("/api/v1/jobs/{id}/thumbnail", get(job_thumbnail))
        .route("/api/v1/jobs/{id}/output", get(job_output))
        .route(
            "/api/v1/preview",
            post(preview).layer(DefaultBodyLimit::max(MAX_JOB_BODY_BYTES)),
        )
        .route("/api/v1/events", get(events))
        .route(
            "/api/v1/design",
            post(design).layer(DefaultBodyLimit::max(MAX_JOB_BODY_BYTES)),
        );
    if extra.is_none() {
        router = router.route("/", get(root));
    }
    let router = router
        .route("/m", get(mobile_page))
        .route("/m/", get(mobile_page))
        .route("/assets/{file}", get(asset))
        .route(crate::share::ICON_PATH, get(shared_printer_icon))
        .route(
            "/ipp/print/{id}",
            post(shared_printer).layer(DefaultBodyLimit::max(crate::share::MAX_REQUEST_BYTES)),
        )
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(state.clone(), cors))
        .with_state(state);
    match extra {
        Some(extra) => router.merge(extra),
        None => router,
    }
}

/// An [`AgentError`] rendered as `{"error": {"code", "message"}}`.
#[derive(Debug)]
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
            Json(ErrorBody { error: &self.0 }),
        )
            .into_response()
    }
}

fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError(AgentError::new(ErrorCode::Internal, err.to_string()))
}

/// The TCP peer address, when the server provided it.
struct Peer(Option<IpAddr>);

impl<S: Send + Sync> FromRequestParts<S> for Peer {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        Ok(Self(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|info| info.0.ip()),
        ))
    }
}

/// The authenticated source of a request to a protected endpoint.
struct Caller(Source);

impl FromRequestParts<AppState> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let Peer(peer) = Peer::from_request_parts(parts, state)
            .await
            .unwrap_or_else(|never| match never {});
        Ok(Self(state.inner.authenticate(&parts.headers, peer)?))
    }
}

/// A JSON body. Unlike `axum::Json`, every rejection is a JSON error.
struct JsonBody<T>(T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for JsonBody<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        let path = request.uri().path();
        let limit = if matches!(path, "/api/v1/jobs" | "/api/v1/design" | "/api/v1/preview") {
            MAX_JOB_BODY_BYTES
        } else {
            MAX_BODY_BYTES
        };
        let is_json = request
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
        if !is_json {
            return Err(ApiError(AgentError::new(
                ErrorCode::BadRequest,
                "Content-Type must be application/json",
            )));
        }
        let bytes = Bytes::from_request(request, state)
            .await
            .map_err(|rejection| {
                if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    ApiError(AgentError::new(
                        ErrorCode::PayloadTooLarge,
                        format!("the request body exceeds {limit} bytes"),
                    ))
                } else {
                    ApiError(AgentError::new(
                        ErrorCode::BadRequest,
                        rejection.body_text(),
                    ))
                }
            })?;
        serde_json::from_slice(&bytes)
            .map(Self)
            .map_err(|err| ApiError(AgentError::new(ErrorCode::BadRequest, err.to_string())))
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct Health {
    pub name: &'static str,
    pub version: &'static str,
    pub api: &'static str,
}

async fn health() -> Json<Health> {
    Json(Health {
        name: crate::SERVICE_NAME,
        version: crate::VERSION,
        api: "v1",
    })
}

#[derive(Serialize)]
struct Authorized {
    authorized: bool,
}

async fn authorize(
    State(state): State<AppState>,
    Peer(peer): Peer,
    headers: HeaderMap,
) -> Result<Json<Authorized>, ApiError> {
    let origin = headers
        .get(ORIGIN)
        .ok_or_else(|| AgentError::new(ErrorCode::BadRequest, "the Origin header is required"))?;
    if !peer.is_some_and(|ip| ip.to_canonical().is_loopback()) {
        return Err(ApiError(AgentError::new(
            ErrorCode::OriginNotAuthorized,
            "origins can only be authorized from this computer",
        )));
    }
    let origin = origin
        .to_str()
        .map_err(|_| AgentError::new(ErrorCode::BadRequest, "malformed Origin header"))?;
    let origin = normalize_origin(origin)?;
    state.inner.authorize_origin(origin).await?;
    Ok(Json(Authorized { authorized: true }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PairBody {
    code: String,
    #[serde(default)]
    device_name: Option<String>,
}

#[derive(Serialize)]
struct Paired {
    token: String,
    device: Device,
}

async fn pair(
    State(state): State<AppState>,
    JsonBody(body): JsonBody<PairBody>,
) -> Result<Json<Paired>, ApiError> {
    let inner = Arc::clone(&state.inner);
    // Pairing persists the device, which is file I/O.
    let (token, device) =
        tokio::task::spawn_blocking(move || inner.pair(&body.code, body.device_name.as_deref()))
            .await
            .map_err(internal)??;
    Ok(Json(Paired { token, device }))
}

#[derive(Serialize)]
struct PrinterList {
    printers: Vec<Printer>,
}

async fn list_printers(State(state): State<AppState>, _: Caller) -> Json<PrinterList> {
    Json(PrinterList {
        printers: printers::without_addresses(state.inner.printer_list()),
    })
}

async fn printer_capabilities(
    State(state): State<AppState>,
    _: Caller,
    id: Result<Path<String>, PathRejection>,
) -> Result<Json<Capabilities>, ApiError> {
    let Path(id) = id.map_err(|_| {
        ApiError(AgentError::new(
            ErrorCode::PrinterNotFound,
            "no such printer",
        ))
    })?;
    Ok(Json(state.inner.capabilities(&id)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateJob {
    #[serde(default)]
    printer: Option<String>,
    content: JobContent,
    #[serde(default)]
    copies: Option<u16>,
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    document_name: Option<String>,
    #[serde(default, alias = "printOptions")]
    options: Option<PrintOptions>,
    #[serde(default)]
    wait: bool,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

async fn create_job(
    State(state): State<AppState>,
    Caller(source): Caller,
    JsonBody(body): JsonBody<CreateJob>,
) -> Result<Response, ApiError> {
    let wait = match body.timeout_ms {
        Some(ms) if !WAIT_RANGE_MS.contains(&ms) => {
            return Err(ApiError(AgentError::new(
                ErrorCode::BadRequest,
                format!(
                    "timeoutMs must be {}..={}",
                    WAIT_RANGE_MS.start(),
                    WAIT_RANGE_MS.end()
                ),
            )));
        }
        Some(ms) => Duration::from_millis(ms),
        None => DEFAULT_WAIT,
    };
    let request = JobRequest {
        printer: body.printer,
        content: body.content,
        copies: body.copies,
        idempotency_key: body.idempotency_key,
        document_name: body.document_name,
        options: body.options,
    };
    let submitted = state.inner.submit_job(request, source)?;
    let status = if submitted.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let record = if body.wait {
        wait_for_outcome(&state.inner, submitted.watch, &submitted.record.id, wait).await?
    } else {
        submitted.record
    };
    Ok((status, Json(record)).into_response())
}

/// Cancels the job if the waiting request is dropped (client disconnected)
/// while the job is still queued.
struct DisconnectGuard<'a> {
    inner: &'a Inner,
    job: &'a str,
    armed: bool,
}

impl Drop for DisconnectGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let error = AgentError::new(
                ErrorCode::ClientDisconnected,
                "the client disconnected before the job was sent",
            );
            // Fails harmlessly when the job already left the queue.
            let _ = self
                .inner
                .abort_queued(self.job, JobState::Canceled, Some(error));
        }
    }
}

/// Holds the request until the job ends or `timeout` elapses. A job still
/// queued at the timeout expires; one already sending is reported as is,
/// because it may still print.
async fn wait_for_outcome(
    inner: &Inner,
    mut watch: watch::Receiver<JobRecord>,
    id: &str,
    timeout: Duration,
) -> Result<JobRecord, ApiError> {
    let mut guard = DisconnectGuard {
        inner,
        job: id,
        armed: true,
    };
    let finished = tokio::time::timeout(timeout, watch.wait_for(|r| r.is_settled()))
        .await
        .is_ok();
    guard.armed = false;
    let record = if finished {
        watch.borrow().clone()
    } else {
        let error = AgentError::new(
            ErrorCode::WaitTimeout,
            format!("the job was not sent within {} ms", timeout.as_millis()),
        );
        match inner.abort_queued(id, JobState::Expired, Some(error)) {
            Ok(record) => record,
            Err(_) => watch.borrow().clone(),
        }
    };
    match (&record.state, &record.error) {
        (JobState::Failed | JobState::Canceled | JobState::Expired, Some(error)) => {
            Err(ApiError(error.clone()))
        }
        _ => Ok(record),
    }
}

#[derive(Serialize)]
struct JobList {
    jobs: Vec<JobRecord>,
}

async fn list_jobs(State(state): State<AppState>, Caller(source): Caller) -> Json<JobList> {
    Json(JobList {
        jobs: state.inner.job_list(Some(&source)),
    })
}

/// The caller's own job; other sources' jobs do not exist for it.
fn own_job(
    inner: &Inner,
    id: Result<Path<String>, PathRejection>,
    source: &Source,
) -> Result<JobRecord, ApiError> {
    let not_found = || ApiError(AgentError::new(ErrorCode::JobNotFound, "no such job"));
    let Path(id) = id.map_err(|_| not_found())?;
    inner
        .job(&id)
        .filter(|record| record.source.same_principal(source))
        .ok_or_else(not_found)
}

async fn get_job(
    State(state): State<AppState>,
    Caller(source): Caller,
    id: Result<Path<String>, PathRejection>,
) -> Result<Json<JobRecord>, ApiError> {
    Ok(Json(own_job(&state.inner, id, &source)?))
}

async fn cancel_job(
    State(state): State<AppState>,
    Caller(source): Caller,
    id: Result<Path<String>, PathRejection>,
) -> Result<Json<JobRecord>, ApiError> {
    let record = own_job(&state.inner, id, &source)?;
    Ok(Json(state.inner.cancel_job(&record.id)?))
}

/// State of one `/events` stream.
struct EventStream {
    inner: Arc<Inner>,
    receiver: broadcast::Receiver<Event>,
    shutdown: watch::Receiver<bool>,
    source: Source,
    pending: Option<sse::Event>,
}

impl EventStream {
    async fn next(mut self) -> Option<(Result<sse::Event, Infallible>, Self)> {
        if let Some(event) = self.pending.take() {
            return Some((Ok(event), self));
        }
        loop {
            let received = tokio::select! {
                _ = self.shutdown.wait_for(|stop| *stop) => return None,
                received = self.receiver.recv() => received,
            };
            let event = match received {
                Ok(Event::Job { job }) if job.source.same_principal(&self.source) => {
                    sse_event("job", &job)
                }
                Ok(Event::Printers { printers }) => sse_event("printers", &printer_list(printers)),
                // Revoking access ends the stream.
                Ok(Event::Devices { .. } | Event::Origins { .. }) => {
                    if !self.inner.still_authorized(&self.source) {
                        return None;
                    }
                    continue;
                }
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "event stream lagged; resending printers");
                    sse_event("printers", &printer_list(self.inner.printer_list()))
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            };
            if let Some(event) = event {
                return Some((Ok(event), self));
            }
        }
    }
}

fn printer_list(printers: Vec<Printer>) -> PrinterList {
    PrinterList {
        printers: printers::without_addresses(printers),
    }
}

fn sse_event(name: &str, data: &impl Serialize) -> Option<sse::Event> {
    match serde_json::to_string(data) {
        Ok(json) => Some(sse::Event::default().event(name).data(json)),
        Err(err) => {
            tracing::error!(error = %err, "cannot encode event");
            None
        }
    }
}

async fn events(State(state): State<AppState>, Caller(source): Caller) -> Response {
    // Subscribe before taking the snapshot so no change falls in between.
    let receiver = state.inner.subscribe();
    let stream = EventStream {
        pending: sse_event("printers", &printer_list(state.inner.printer_list())),
        inner: state.inner,
        receiver,
        shutdown: state.shutdown,
        source,
    };
    let sse = Sse::new(futures_util::stream::unfold(stream, EventStream::next))
        .keep_alive(KeepAlive::new().interval(SSE_KEEPALIVE).text("keepalive"));
    ([(CACHE_CONTROL, "no-store")], sse).into_response()
}

async fn root() -> Response {
    (StatusCode::FOUND, [(LOCATION, "/m/")]).into_response()
}

async fn mobile_page(State(state): State<AppState>) -> Response {
    static_file(&state, "mobile.html", "no-cache")
}

async fn asset(
    State(state): State<AppState>,
    file: Result<Path<String>, PathRejection>,
) -> Response {
    let Ok(Path(file)) = file else {
        return not_found().await.into_response();
    };
    // One plain path segment only: no traversal, no hidden files.
    if file.is_empty() || file.starts_with('.') || file.contains(['/', '\\']) {
        return not_found().await.into_response();
    }
    static_file(
        &state,
        &format!("assets/{file}"),
        "public, max-age=31536000, immutable",
    )
}

fn static_file(state: &AppState, path: &str, cache: &'static str) -> Response {
    let Some((bytes, mime)) = state
        .inner
        .assets
        .as_ref()
        .and_then(|assets| assets.get(path))
    else {
        return ApiError(AgentError::new(ErrorCode::NotFound, "no such file")).into_response();
    };
    let Ok(mime) = HeaderValue::from_str(&mime) else {
        return internal("invalid MIME type").into_response();
    };
    (
        [
            (CONTENT_TYPE, mime),
            (CACHE_CONTROL, HeaderValue::from_static(cache)),
            (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
        ],
        Body::from(bytes),
    )
        .into_response()
}

/// IPP requests to a printer shared on the LAN (AirPrint / Mopria).
async fn shared_printer(
    State(state): State<AppState>,
    Peer(peer): Peer,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let answer = crate::share::serve(state.inner, peer, id, &headers, body).await?;
    Ok(([(CONTENT_TYPE, "application/ipp")], answer).into_response())
}

async fn shared_printer_icon(headers: HeaderMap) -> Result<Response, ApiError> {
    let png = crate::share::icon(&headers)?;
    Ok((
        [
            (CONTENT_TYPE, "image/png"),
            (CACHE_CONTROL, "public, max-age=86400"),
        ],
        png,
    )
        .into_response())
}

async fn not_found() -> ApiError {
    ApiError(AgentError::new(ErrorCode::NotFound, "no such endpoint"))
}

async fn method_not_allowed() -> Response {
    let mut response =
        ApiError(AgentError::new(ErrorCode::BadRequest, "method not allowed")).into_response();
    *response.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
    response
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RouteAccess {
    /// Readable by any origin: health, authorize, pair.
    Public,
    /// Readable only by approved origins.
    Protected,
}

fn route_access(path: &str) -> Option<RouteAccess> {
    let rest = path.strip_prefix("/api/v1/")?;
    match rest {
        "health" | "authorize" | "pair" => Some(RouteAccess::Public),
        "printers" | "jobs" | "events" | "design" | "preview" => Some(RouteAccess::Protected),
        _ => {
            let job = rest.strip_prefix("jobs/").is_some_and(|tail| {
                let (id, rest) = match tail.split_once('/') {
                    Some((id, rest)) => (id, Some(rest)),
                    None => (tail, None),
                };
                !id.is_empty() && matches!(rest, None | Some("thumbnail") | Some("output"))
            });
            let capabilities = rest
                .strip_prefix("printers/")
                .and_then(|tail| tail.strip_suffix("/capabilities"))
                .filter(|id| !id.is_empty() && !id.contains('/'));
            (job || capabilities.is_some()).then_some(RouteAccess::Protected)
        }
    }
}

/// CORS without wildcards: public endpoints mirror any `Origin`, the others
/// only approved origins. Answers preflights itself, including Private
/// Network Access.
async fn cors(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let Some(access) = route_access(request.uri().path()) else {
        return next.run(request).await;
    };
    let origin = request.headers().get(ORIGIN).cloned();
    let allowed = origin.filter(|origin| match access {
        RouteAccess::Public => true,
        RouteAccess::Protected => origin
            .to_str()
            .is_ok_and(|raw| state.inner.raw_origin_approved(raw)),
    });
    let preflight = request.method() == Method::OPTIONS
        && request
            .headers()
            .contains_key(ACCESS_CONTROL_REQUEST_METHOD);
    let mut response = if preflight {
        let mut response = StatusCode::NO_CONTENT.into_response();
        let headers = response.headers_mut();
        headers.insert(
            ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, DELETE"),
        );
        headers.insert(
            ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("content-type, authorization"),
        );
        headers.insert(ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
        headers.insert(
            ACCESS_CONTROL_ALLOW_PRIVATE_NETWORK,
            HeaderValue::from_static("true"),
        );
        response
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();
    headers.append(VARY, HeaderValue::from_static("Origin"));
    if let Some(origin) = allowed {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    response
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PreviewBody {
    #[serde(default)]
    printer: Option<String>,
    content: JobContent,
    #[serde(default)]
    copies: Option<u16>,
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    document_name: Option<String>,
    #[serde(default, alias = "printOptions")]
    options: Option<PrintOptions>,
    #[serde(default)]
    max_pages: Option<u8>,
}

/// Page images of a job without printing it.
async fn preview(
    State(state): State<AppState>,
    Caller(_source): Caller,
    JsonBody(body): JsonBody<PreviewBody>,
) -> Result<Json<crate::Preview>, ApiError> {
    let request = JobRequest {
        printer: body.printer,
        content: body.content,
        copies: body.copies,
        idempotency_key: body.idempotency_key,
        document_name: body.document_name,
        options: body.options,
    };
    Ok(Json(state.inner.preview(request, body.max_pages).await?))
}

/// The caller's job id from the path; malformed ids do not exist.
fn job_id_from_path(id: Result<Path<String>, PathRejection>) -> Result<String, ApiError> {
    id.map(|Path(id)| id)
        .map_err(|_| ApiError(AgentError::new(ErrorCode::JobNotFound, "no such job")))
}

/// Page-1 thumbnail of the caller's job as PNG.
async fn job_thumbnail(
    State(state): State<AppState>,
    Caller(source): Caller,
    id: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let id = job_id_from_path(id)?;
    let png = state.inner.job_thumbnail(&id, Some(&source))?;
    Ok((
        [
            (CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
        ],
        Body::from(Bytes::from_owner(png)),
    )
        .into_response())
}

/// What the caller's job sent to its printer.
async fn job_output(
    State(state): State<AppState>,
    Caller(source): Caller,
    id: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let id = job_id_from_path(id)?;
    let (info, bytes) = state.inner.job_output(&id, Some(&source))?;
    let disposition = HeaderValue::from_str(&format!(
        "attachment; filename=\"{id}.{}\"",
        info.kind.extension(&bytes)
    ))
    .map_err(|_| internal("cannot address the output"))?;
    Ok((
        [
            (
                CONTENT_TYPE,
                HeaderValue::from_static(info.kind.mime(&bytes)),
            ),
            (CONTENT_DISPOSITION, disposition),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
        ],
        Body::from(Bytes::from_owner(bytes)),
    )
        .into_response())
}

#[derive(Serialize)]
struct Designed {
    template: crate::template::PrintTemplate,
}

/// Opens the designer for the calling page and holds the request until the
/// user saves (`{"template": …}`), cancels (`design_canceled`) or two
/// hours pass (`wait_timeout`). A client that disconnects ends the session.
async fn design(
    State(state): State<AppState>,
    Caller(source): Caller,
    JsonBody(body): JsonBody<crate::design::DesignInput>,
) -> Result<Json<Designed>, ApiError> {
    let template = state
        .inner
        .design(source, body, crate::design::DESIGN_TIMEOUT)
        .await?;
    Ok(Json(Designed { template }))
}

#[cfg(test)]
mod tests;

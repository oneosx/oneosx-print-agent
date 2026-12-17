//! Turns a request message of a non-HTTP channel (Bluetooth, the cloud
//! relay) into a request on the HTTP router, so those clients get exactly
//! the HTTP API's authorization, validation and job queue.

use std::net::{Ipv4Addr, SocketAddr};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, HOST};
use axum::http::{HeaderValue, Method, Request, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tower::ServiceExt as _;

use crate::error::{AgentError, ErrorCode};

/// The peer address tunneled requests carry: neither loopback nor a LAN
/// address, so origin-based authorization never applies to them.
const PEER: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);

/// What a channel may reach and how much it may receive.
pub(crate) struct Channel {
    /// For messages: "no such endpoint over {name}".
    name: &'static str,
    /// Largest response; bigger responses become `payload_too_large`.
    pub(crate) max_response: usize,
    /// Whether `method` + `path` (without query) is reachable.
    allowed: fn(&Method, &str) -> bool,
}

/// Bluetooth: the API without event streams and origin authorization.
pub(crate) const BLUETOOTH: Channel = Channel {
    name: "Bluetooth",
    max_response: 1024 * 1024,
    allowed: bluetooth_allowed,
};

/// The cloud relay: like Bluetooth plus previews, minus `POST pair`
/// (pairing over the relay is the pair envelope).
pub(crate) const RELAY: Channel = Channel {
    name: "the relay",
    max_response: 8 * 1024 * 1024,
    allowed: relay_allowed,
};

/// A request message: `{"method","path","token"?,"body"?}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TunnelRequest {
    pub(crate) method: String,
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) token: Option<String>,
    #[serde(default)]
    pub(crate) body: Option<Value>,
}

/// The router's answer: status and JSON body (`null` for other bodies).
pub(crate) struct TunnelResponse {
    pub(crate) status: StatusCode,
    pub(crate) body: Value,
}

impl TunnelResponse {
    pub(crate) fn error(status: StatusCode, error: &AgentError) -> Self {
        Self {
            status,
            body: serde_json::to_value(ErrorBody { error }).unwrap_or(Value::Null),
        }
    }
}

#[derive(Serialize)]
struct Envelope<'a> {
    status: u16,
    body: &'a Value,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    error: &'a AgentError,
}

/// A response that never reached the router.
struct Reply {
    status: StatusCode,
    error: AgentError,
}

impl Reply {
    fn new(status: StatusCode, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            status,
            error: AgentError::new(code, message),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Dispatcher {
    router: Router,
    channel: &'static Channel,
}

impl Dispatcher {
    pub(crate) fn new(router: Router, channel: &'static Channel) -> Self {
        Self { router, channel }
    }

    /// Answers one request message with a response message
    /// (`{"status","body"}` as UTF-8 JSON) of at most the channel's
    /// response size.
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "linux", windows)),
        allow(dead_code)
    )]
    pub(crate) async fn handle(&self, message: &[u8]) -> Vec<u8> {
        let response = match serde_json::from_slice::<TunnelRequest>(message) {
            Ok(request) => self.dispatch(request).await,
            Err(err) => TunnelResponse::error(
                StatusCode::BAD_REQUEST,
                &AgentError::new(
                    ErrorCode::BadRequest,
                    format!("invalid request message: {err}"),
                ),
            ),
        };
        let message = envelope(response.status, &response.body);
        if message.len() > self.channel.max_response {
            return self.too_large_message();
        }
        message
    }

    /// Runs one request through the router. The body is read up to the
    /// channel's response size.
    pub(crate) async fn dispatch(&self, request: TunnelRequest) -> TunnelResponse {
        let request = match self.build_request(request) {
            Ok(request) => request,
            Err(reply) => return TunnelResponse::error(reply.status, &reply.error),
        };
        let Ok(response) = self.router.clone().oneshot(request).await;
        let status = response.status();
        let is_json = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
        let bytes =
            match axum::body::to_bytes(response.into_body(), self.channel.max_response).await {
                Ok(bytes) => bytes,
                Err(_) => return self.too_large(),
            };
        let body = if is_json {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        TunnelResponse { status, body }
    }

    fn too_large(&self) -> TunnelResponse {
        TunnelResponse::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            &AgentError::new(
                ErrorCode::PayloadTooLarge,
                format!("the response exceeds {} bytes", self.channel.max_response),
            ),
        )
    }

    #[cfg_attr(
        not(any(target_os = "macos", target_os = "linux", windows)),
        allow(dead_code)
    )]
    fn too_large_message(&self) -> Vec<u8> {
        let response = self.too_large();
        envelope(response.status, &response.body)
    }

    fn build_request(&self, request: TunnelRequest) -> Result<Request<Body>, Reply> {
        let channel = self.channel.name;
        let not_found = || {
            Reply::new(
                StatusCode::NOT_FOUND,
                ErrorCode::NotFound,
                format!("no such endpoint over {channel}"),
            )
        };
        let method = match request.method.as_str() {
            "GET" => Method::GET,
            "POST" => Method::POST,
            "DELETE" => Method::DELETE,
            _ => return Err(not_found()),
        };
        let path = request
            .path
            .split_once('?')
            .map_or(request.path.as_str(), |(path, _)| path);
        if !(self.channel.allowed)(&method, path) {
            return Err(not_found());
        }
        if method == Method::POST
            && path == "/api/v1/jobs"
            && request
                .body
                .as_ref()
                .and_then(|body| body.get("wait"))
                .is_some_and(|wait| *wait == Value::Bool(true))
        {
            return Err(Reply::new(
                StatusCode::BAD_REQUEST,
                ErrorCode::BadRequest,
                format!(
                    "wait is not supported over {channel}; poll GET /api/v1/jobs/{{id}} instead"
                ),
            ));
        }
        let mut builder = Request::builder()
            .method(method)
            .uri(request.path.as_str())
            .header(HOST, HeaderValue::from_static("localhost"));
        if let Some(token) = &request.token {
            let value = HeaderValue::try_from(format!("Bearer {token}")).map_err(|_| {
                Reply::new(
                    StatusCode::UNAUTHORIZED,
                    ErrorCode::Unauthorized,
                    "missing or invalid credentials",
                )
            })?;
            builder = builder.header(AUTHORIZATION, value);
        }
        let body = match &request.body {
            Some(body) => {
                builder =
                    builder.header(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                Body::from(serde_json::to_vec(body).map_err(|err| {
                    Reply::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        ErrorCode::Internal,
                        err.to_string(),
                    )
                })?)
            }
            None => Body::empty(),
        };
        let mut http_request = builder.body(body).map_err(|_| {
            Reply::new(
                StatusCode::BAD_REQUEST,
                ErrorCode::BadRequest,
                "the request path is not a valid URI path",
            )
        })?;
        http_request.extensions_mut().insert(ConnectInfo(PEER));
        Ok(http_request)
    }
}

/// An `invalid_frame` response message for a broken Bluetooth message.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    allow(dead_code)
)]
pub(crate) fn invalid_frame(reason: &str) -> Vec<u8> {
    error_message(
        StatusCode::BAD_REQUEST,
        &AgentError::new(ErrorCode::InvalidFrame, reason),
    )
}

/// A `{"status","body"}` response message carrying `error`.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    allow(dead_code)
)]
pub(crate) fn error_message(status: StatusCode, error: &AgentError) -> Vec<u8> {
    let response = TunnelResponse::error(status, error);
    envelope(response.status, &response.body)
}

fn envelope(status: StatusCode, body: &Value) -> Vec<u8> {
    // Serializing a `Value` cannot fail.
    serde_json::to_vec(&Envelope {
        status: status.as_u16(),
        body,
    })
    .unwrap_or_default()
}

/// `/api/v1/` + `rest` of a path, if it has that prefix.
fn api_path(path: &str) -> Option<&str> {
    path.strip_prefix("/api/v1/")
}

fn is_segment(id: &str) -> bool {
    !id.is_empty() && !id.contains('/')
}

/// The read endpoints and job management every channel reaches.
fn common_allowed(method: &Method, rest: &str) -> bool {
    match *method {
        Method::GET => {
            matches!(rest, "health" | "printers" | "jobs")
                || rest.strip_prefix("jobs/").is_some_and(is_segment)
                || rest
                    .strip_prefix("printers/")
                    .and_then(|tail| tail.strip_suffix("/capabilities"))
                    .is_some_and(is_segment)
        }
        Method::POST => rest == "jobs",
        Method::DELETE => rest.strip_prefix("jobs/").is_some_and(is_segment),
        _ => false,
    }
}

/// The endpoints reachable over Bluetooth. Event streams and origin
/// authorization are HTTP-only.
fn bluetooth_allowed(method: &Method, path: &str) -> bool {
    api_path(path).is_some_and(|rest| {
        common_allowed(method, rest) || (*method == Method::POST && rest == "pair")
    })
}

/// The endpoints reachable over the relay.
fn relay_allowed(method: &Method, path: &str) -> bool {
    api_path(path).is_some_and(|rest| {
        common_allowed(method, rest) || (*method == Method::POST && rest == "preview")
    })
}

#[cfg(test)]
mod tests {
    use axum::extract::Path;
    use axum::http::HeaderMap;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use serde_json::json;

    use super::*;

    /// Echoes what the router saw.
    async fn echo(
        ConnectInfo(peer): ConnectInfo<SocketAddr>,
        method: Method,
        headers: HeaderMap,
        uri: axum::http::Uri,
        body: axum::body::Bytes,
    ) -> Json<Value> {
        let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        Json(json!({
            "peer": peer.to_string(),
            "method": method.as_str(),
            "uri": uri.to_string(),
            "host": header("host"),
            "origin": header("origin"),
            "authorization": header("authorization"),
            "contentType": header("content-type"),
            "body": String::from_utf8_lossy(&body),
        }))
    }

    fn router() -> Router {
        Router::new()
            .route("/api/v1/health", get(echo))
            .route("/api/v1/pair", post(echo))
            .route("/api/v1/printers", get(echo))
            .route("/api/v1/printers/{id}/capabilities", get(echo))
            .route("/api/v1/jobs", get(echo).post(echo))
            .route("/api/v1/jobs/{id}", get(echo).delete(echo))
            .route("/api/v1/preview", post(echo))
            .route("/api/v1/events", get(echo))
            .route("/api/v1/authorize", post(echo))
            .route(
                "/api/v1/text/{id}",
                get(|Path(id): Path<String>| async move { id }),
            )
    }

    async fn call_over(channel: &'static Channel, request: Value) -> (u16, Value) {
        let message = serde_json::to_vec(&request).unwrap();
        let response = Dispatcher::new(router(), channel).handle(&message).await;
        let response: Value = serde_json::from_slice(&response).unwrap();
        let status = response["status"].as_u64().unwrap();
        (u16::try_from(status).unwrap(), response["body"].clone())
    }

    async fn call(request: Value) -> (u16, Value) {
        call_over(&BLUETOOTH, request).await
    }

    fn error_code(body: &Value) -> &str {
        body["error"]["code"].as_str().unwrap_or_default()
    }

    #[tokio::test]
    async fn forwards_allowed_requests_with_fixed_host_and_peer() {
        let (status, body) = call(json!({
            "method": "POST",
            "path": "/api/v1/jobs",
            "token": "secret",
            "body": { "content": { "type": "raw" }, "wait": false },
        }))
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["peer"], "0.0.0.0:0");
        assert_eq!(body["method"], "POST");
        assert_eq!(body["uri"], "/api/v1/jobs");
        assert_eq!(body["host"], "localhost");
        assert_eq!(body["origin"], Value::Null);
        assert_eq!(body["authorization"], "Bearer secret");
        assert_eq!(body["contentType"], "application/json");
        let sent: Value = serde_json::from_str(body["body"].as_str().unwrap()).unwrap();
        assert_eq!(sent, json!({ "content": { "type": "raw" }, "wait": false }));
    }

    #[tokio::test]
    async fn requests_without_token_or_body_carry_neither() {
        let (status, body) = call(json!({ "method": "GET", "path": "/api/v1/health" })).await;
        assert_eq!(status, 200);
        assert_eq!(body["authorization"], Value::Null);
        assert_eq!(body["contentType"], Value::Null);
        assert_eq!(body["body"], "");
    }

    const COMMON: [(&str, &str); 7] = [
        ("GET", "/api/v1/health"),
        ("GET", "/api/v1/printers"),
        ("GET", "/api/v1/printers/p1/capabilities"),
        ("POST", "/api/v1/jobs"),
        ("GET", "/api/v1/jobs"),
        ("GET", "/api/v1/jobs/j1"),
        ("DELETE", "/api/v1/jobs/j1"),
    ];

    #[tokio::test]
    async fn every_listed_endpoint_is_reachable() {
        for (channel, extra) in [
            (&BLUETOOTH, ("POST", "/api/v1/pair")),
            (&RELAY, ("POST", "/api/v1/preview")),
        ] {
            for (method, path) in COMMON.into_iter().chain([extra]) {
                let (status, body) =
                    call_over(channel, json!({ "method": method, "path": path })).await;
                assert_eq!(status, 200, "{} {method} {path}", channel.name);
                assert_eq!(body["uri"], path);
            }
        }
    }

    #[tokio::test]
    async fn other_endpoints_are_not_found() {
        let others = [
            ("GET", "/api/v1/events"),
            ("POST", "/api/v1/authorize"),
            ("DELETE", "/api/v1/printers"),
            ("PUT", "/api/v1/jobs"),
            ("get", "/api/v1/health"),
            ("GET", "/api/v1/jobs/"),
            ("GET", "/api/v1/jobs/a/b"),
            ("GET", "/api/v1/printers//capabilities"),
            ("GET", "/m/"),
            ("GET", "http://example.com/api/v1/health"),
            ("GET", "/api/v1/text/x"),
        ];
        for (channel, extra) in [
            (&BLUETOOTH, ("POST", "/api/v1/preview")),
            (&RELAY, ("POST", "/api/v1/pair")),
        ] {
            for (method, path) in others.into_iter().chain([extra]) {
                let (status, body) =
                    call_over(channel, json!({ "method": method, "path": path })).await;
                assert_eq!(status, 404, "{} {method} {path}", channel.name);
                assert_eq!(error_code(&body), "not_found");
            }
        }
    }

    #[tokio::test]
    async fn wait_is_rejected() {
        for channel in [&BLUETOOTH, &RELAY] {
            let (status, body) = call_over(
                channel,
                json!({
                    "method": "POST",
                    "path": "/api/v1/jobs",
                    "body": { "content": { "type": "raw" }, "wait": true },
                }),
            )
            .await;
            assert_eq!(status, 400);
            assert_eq!(error_code(&body), "bad_request");
        }
    }

    #[tokio::test]
    async fn malformed_requests_are_bad_requests() {
        for message in [
            b"not json".as_slice(),
            br#"{"method":"GET"}"#,
            br#"{"method":"GET","path":"/api/v1/health","origin":"https://a.example"}"#,
            br#"{"method":"GET","path":"/api/v1/jobs/a b"}"#,
            &[0xff, 0xfe],
        ] {
            let response = Dispatcher::new(router(), &BLUETOOTH).handle(message).await;
            let response: Value = serde_json::from_slice(&response).unwrap();
            assert_eq!(
                response["status"],
                400,
                "{}",
                String::from_utf8_lossy(message)
            );
            assert_eq!(error_code(&response["body"]), "bad_request");
        }
    }

    #[tokio::test]
    async fn control_characters_in_token_are_unauthorized() {
        let (status, body) = call(json!({
            "method": "GET",
            "path": "/api/v1/printers",
            "token": "a\nb",
        }))
        .await;
        assert_eq!(status, 401);
        assert_eq!(error_code(&body), "unauthorized");
    }

    #[tokio::test]
    async fn query_strings_are_forwarded() {
        let (status, body) = call(json!({ "method": "GET", "path": "/api/v1/jobs?limit=5" })).await;
        assert_eq!(status, 200);
        assert_eq!(body["uri"], "/api/v1/jobs?limit=5");
    }

    #[tokio::test]
    async fn oversized_responses_are_replaced() {
        for channel in [&BLUETOOTH, &RELAY] {
            let size = channel.max_response;
            let router = Router::new().route(
                "/api/v1/printers/{id}/capabilities",
                get(move || async move { Json(json!({ "data": "x".repeat(size) })) }),
            );
            let message = br#"{"method":"GET","path":"/api/v1/printers/p/capabilities"}"#;
            let response = Dispatcher::new(router, channel).handle(message).await;
            let response: Value = serde_json::from_slice(&response).unwrap();
            assert_eq!(response["status"], 413);
            assert_eq!(error_code(&response["body"]), "payload_too_large");
        }
    }

    #[tokio::test]
    async fn non_json_bodies_become_null() {
        let router = Router::new().route("/api/v1/health", get(|| async { "plain" }));
        let message = br#"{"method":"GET","path":"/api/v1/health"}"#;
        let response = Dispatcher::new(router, &BLUETOOTH).handle(message).await;
        let response: Value = serde_json::from_slice(&response).unwrap();
        assert_eq!(response, json!({ "status": 200, "body": null }));
    }
}

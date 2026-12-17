//! In-process relay with fake agent WebSocket clients and a plain HTTP
//! client.

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::http::{AppState, CLOSE_REPLACED, MAX_ENVELOPE_BYTES, Settings, router};
use crate::limit::Rate;

/// The protocol test vector: secret bytes 00..1f and its agent id.
const SECRET: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
const AGENT_ID: &str = "mIUHMdpD1aeqtGJ7kxHMgA";

type Agent = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Relay {
    addr: SocketAddr,
    state: AppState,
}

fn settings() -> Settings {
    Settings {
        request_timeout: Duration::from_secs(5),
        ..Settings::new(false)
    }
}

async fn start(settings: Settings) -> Relay {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = AppState::new(settings);
    let app = router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Relay { addr, state }
}

impl Relay {
    /// Connects a fake agent and waits until the relay registered it.
    async fn agent(&self) -> Agent {
        let previous = self.state.hub.get(AGENT_ID);
        let agent = connect(self.addr, Some(SECRET)).await.unwrap();
        eventually(|| {
            self.state.hub.get(AGENT_ID).is_some_and(|conn| {
                previous
                    .as_ref()
                    .is_none_or(|previous| !std::sync::Arc::ptr_eq(previous, &conn))
            })
        })
        .await;
        agent
    }

    async fn post(&self, agent: &str, body: &str) -> HttpResponse {
        http(
            self.addr,
            "POST",
            &format!("/v1/agents/{agent}"),
            &[("Content-Type", "application/json")],
            body,
        )
        .await
    }
}

async fn connect(addr: SocketAddr, secret: Option<&str>) -> Result<Agent, tungstenite::Error> {
    let mut request = format!("ws://{addr}/v1/agent")
        .into_client_request()
        .unwrap();
    if let Some(secret) = secret {
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {secret}").parse().unwrap());
    }
    tokio_tungstenite::connect_async(request)
        .await
        .map(|(agent, _)| agent)
}

/// Polls `check` for up to 5 s.
async fn eventually(mut check: impl FnMut() -> bool) {
    for _ in 0..500 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition not reached in time");
}

/// The next relay request frame the fake agent receives.
async fn next_request(agent: &mut Agent) -> Value {
    loop {
        match agent.next().await.unwrap().unwrap() {
            Message::Text(text) => {
                let frame: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(frame["type"], "request");
                return frame;
            }
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("unexpected frame {other:?}"),
        }
    }
}

/// Answers every request with `{"echo": <envelope>}`.
async fn echo(mut agent: Agent) {
    while let Some(Ok(message)) = agent.next().await {
        if let Message::Text(text) = message {
            let frame: Value = serde_json::from_str(&text).unwrap();
            let reply = json!({
                "type": "response",
                "id": frame["id"],
                "envelope": { "echo": frame["envelope"] },
            });
            if agent
                .send(Message::Text(reply.to_string().into()))
                .await
                .is_err()
            {
                return;
            }
        }
    }
}

/// Reads frames (answering pings) but never answers requests.
async fn silent(mut agent: Agent) {
    while let Some(Ok(_)) = agent.next().await {}
}

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }

    fn error_code(&self) -> String {
        self.json()["error"]["code"].as_str().unwrap().to_owned()
    }
}

/// One HTTP/1.1 request over a fresh connection. A `Content-Length` in
/// `headers` replaces the body's.
async fn http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: relay.test\r\nConnection: close\r\n");
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("content-length"))
    {
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let raw = String::from_utf8(raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap();
            (name.to_owned(), value.trim().to_owned())
        })
        .collect();
    HttpResponse {
        status,
        headers,
        body: body.to_owned(),
    }
}

#[tokio::test]
async fn forwards_an_envelope_and_returns_the_agent_response() {
    let relay = start(settings()).await;
    let mut agent = relay.agent().await;
    // Unknown and malformed frames are ignored.
    agent
        .send(Message::Text(r#"{"type":"hello"}"#.into()))
        .await
        .unwrap();
    agent.send(Message::Text("not json".into())).await.unwrap();
    agent
        .send(Message::Text(
            r#"{"type":"response","id":"999","envelope":{}}"#.into(),
        ))
        .await
        .unwrap();
    tokio::spawn(echo(agent));

    let envelope = json!({"v": 1, "type": "request", "device": "d", "nonce": "n", "data": "x"});
    let response = http(
        relay.addr,
        "POST",
        &format!("/v1/agents/{AGENT_ID}"),
        &[
            ("Content-Type", "application/json"),
            ("Origin", "https://shop.example"),
        ],
        &envelope.to_string(),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.header("content-type"), Some("application/json"));
    assert_eq!(response.json(), json!({ "echo": envelope }));
    assert_eq!(
        response.header("access-control-allow-origin"),
        Some("https://shop.example")
    );
    assert_eq!(response.header("vary"), Some("origin"));
    assert!(
        response
            .header("access-control-allow-credentials")
            .is_none()
    );

    // Concurrent requests each get their own answer.
    let answers = futures_util::future::join_all((0..8).map(|n| {
        let relay = &relay;
        async move {
            (
                n,
                relay.post(AGENT_ID, &json!({ "n": n }).to_string()).await,
            )
        }
    }))
    .await;
    for (n, response) in answers {
        assert_eq!(response.json(), json!({ "echo": { "n": n } }));
    }
    assert_eq!(relay.state.hub.get(AGENT_ID).unwrap().pending_count(), 0);
}

#[tokio::test]
async fn no_agent_is_relay_offline() {
    let relay = start(settings()).await;
    let response = relay.post(AGENT_ID, "{}").await;
    assert_eq!(response.status, 404);
    assert_eq!(response.error_code(), "relay_offline");
}

#[tokio::test]
async fn malformed_requests_are_bad_requests() {
    let relay = start(settings()).await;
    tokio::spawn(echo(relay.agent().await));
    for (agent, body) in [
        ("not-an-agent-id", "{}"),
        ("mIUHMdpD1aeqtGJ7kxHMg", "{}"),
        (AGENT_ID, "not json"),
        (AGENT_ID, "[1, 2]"),
        (AGENT_ID, r#"{"a": 1} trailing"#),
        (AGENT_ID, ""),
    ] {
        let response = relay.post(agent, body).await;
        assert_eq!(response.status, 400, "{agent} {body}");
        assert_eq!(response.error_code(), "bad_request");
    }
}

#[tokio::test]
async fn an_unanswered_request_times_out() {
    let relay = start(Settings {
        request_timeout: Duration::from_millis(300),
        ..settings()
    })
    .await;
    tokio::spawn(silent(relay.agent().await));
    let response = relay.post(AGENT_ID, "{}").await;
    assert_eq!(response.status, 504);
    assert_eq!(response.error_code(), "relay_timeout");
    assert_eq!(relay.state.hub.get(AGENT_ID).unwrap().pending_count(), 0);
}

#[tokio::test]
async fn an_agent_dropping_mid_request_is_relay_offline() {
    let relay = start(settings()).await;
    let mut agent = relay.agent().await;
    let request = tokio::spawn({
        let addr = relay.addr;
        async move {
            http(
                addr,
                "POST",
                &format!("/v1/agents/{AGENT_ID}"),
                &[],
                r#"{"v":1}"#,
            )
            .await
        }
    });
    let frame = next_request(&mut agent).await;
    assert_eq!(frame["envelope"], json!({"v": 1}));
    assert!(frame["id"].is_string());
    drop(agent);
    let response = request.await.unwrap();
    assert_eq!(response.status, 404);
    assert_eq!(response.error_code(), "relay_offline");
    eventually(|| relay.state.hub.is_empty()).await;
}

#[tokio::test]
async fn a_new_connection_replaces_the_old_one() {
    let relay = start(settings()).await;
    let mut old = relay.agent().await;
    let new = relay.agent().await;
    let close = loop {
        match old.next().await.unwrap().unwrap() {
            Message::Close(frame) => break frame.unwrap(),
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("unexpected frame {other:?}"),
        }
    };
    assert_eq!(u16::from(close.code), CLOSE_REPLACED);
    tokio::spawn(echo(new));
    let response = relay.post(AGENT_ID, r#"{"to":"new"}"#).await;
    assert_eq!(response.json(), json!({"echo": {"to": "new"}}));
}

#[tokio::test]
async fn oversized_envelopes_are_refused() {
    let relay = start(settings()).await;
    let too_large = (MAX_ENVELOPE_BYTES + 1).to_string();
    let response = http(
        relay.addr,
        "POST",
        &format!("/v1/agents/{AGENT_ID}"),
        &[
            ("Content-Type", "application/json"),
            ("Content-Length", &too_large),
        ],
        "",
    )
    .await;
    assert_eq!(response.status, 413);
    assert_eq!(response.error_code(), "payload_too_large");
}

#[tokio::test]
async fn clients_are_rate_limited_per_address() {
    let relay = start(Settings {
        client_rate: Rate {
            per_second: 0.0,
            burst: 2.0,
        },
        ..settings()
    })
    .await;
    for _ in 0..2 {
        assert_eq!(relay.post(AGENT_ID, "{}").await.status, 404);
    }
    let response = relay.post(AGENT_ID, "{}").await;
    assert_eq!(response.status, 429);
    assert_eq!(response.error_code(), "rate_limited");
}

#[tokio::test]
async fn pending_requests_per_agent_are_limited() {
    let relay = start(Settings {
        max_pending: 1,
        request_timeout: Duration::from_millis(500),
        ..settings()
    })
    .await;
    let mut agent = relay.agent().await;
    let first = tokio::spawn({
        let addr = relay.addr;
        async move { http(addr, "POST", &format!("/v1/agents/{AGENT_ID}"), &[], "{}").await }
    });
    next_request(&mut agent).await;
    let second = relay.post(AGENT_ID, "{}").await;
    assert_eq!(second.status, 429);
    assert_eq!(second.error_code(), "rate_limited");
    assert_eq!(first.await.unwrap().error_code(), "relay_timeout");
}

#[tokio::test]
async fn agent_connects_need_a_valid_secret_and_are_rate_limited() {
    let relay = start(Settings {
        connect_rate: Rate {
            per_second: 0.0,
            burst: 3.0,
        },
        ..settings()
    })
    .await;
    for secret in [None, Some("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHg")] {
        match connect(relay.addr, secret).await {
            Err(tungstenite::Error::Http(response)) => assert_eq!(response.status(), 401),
            other => panic!("expected 401, got {other:?}"),
        }
    }
    let _agent = relay.agent().await;
    match connect(relay.addr, Some(SECRET)).await {
        Err(tungstenite::Error::Http(response)) => assert_eq!(response.status(), 429),
        other => panic!("expected 429, got {other:?}"),
    }
}

#[tokio::test]
async fn a_silent_agent_connection_is_dropped() {
    let relay = start(Settings {
        ping_interval: Duration::from_millis(50),
        idle_timeout: Duration::from_millis(300),
        ..settings()
    })
    .await;
    // Never read: the relay's pings go unanswered.
    let _agent = relay.agent().await;
    eventually(|| relay.state.hub.is_empty()).await;
}

#[tokio::test]
async fn shutting_down_closes_agents() {
    let relay = start(settings()).await;
    let mut agent = relay.agent().await;
    relay.state.shut_down();
    match agent.next().await.unwrap().unwrap() {
        Message::Close(Some(frame)) => assert_eq!(u16::from(frame.code), 1001),
        other => panic!("unexpected frame {other:?}"),
    }
    eventually(|| relay.state.hub.is_empty()).await;
}

#[tokio::test]
async fn cors_preflight_reflects_the_origin() {
    let relay = start(settings()).await;
    let response = http(
        relay.addr,
        "OPTIONS",
        &format!("/v1/agents/{AGENT_ID}"),
        &[
            ("Origin", "https://shop.example"),
            ("Access-Control-Request-Method", "POST"),
            ("Access-Control-Request-Headers", "content-type"),
        ],
        "",
    )
    .await;
    assert_eq!(response.status, 204);
    assert_eq!(
        response.header("access-control-allow-origin"),
        Some("https://shop.example")
    );
    assert_eq!(
        response.header("access-control-allow-methods"),
        Some("POST, OPTIONS")
    );
    assert_eq!(
        response.header("access-control-allow-headers"),
        Some("content-type")
    );
    assert_eq!(response.header("vary"), Some("origin"));
    assert!(
        response
            .header("access-control-allow-credentials")
            .is_none()
    );

    // Errors carry CORS headers too, so pages can read the error code.
    let response = http(
        relay.addr,
        "POST",
        &format!("/v1/agents/{AGENT_ID}"),
        &[("Origin", "null")],
        "{}",
    )
    .await;
    assert_eq!(response.status, 404);
    assert_eq!(response.header("access-control-allow-origin"), Some("null"));
}

#[tokio::test]
async fn health_names_the_relay() {
    let relay = start(settings()).await;
    let response = http(
        relay.addr,
        "GET",
        "/v1/health",
        &[("Origin", "https://shop.example")],
        "",
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(
        response.json(),
        json!({"name": "oneosx-print-relay", "version": env!("CARGO_PKG_VERSION")})
    );
    assert_eq!(
        response.header("access-control-allow-origin"),
        Some("https://shop.example")
    );
}

#[tokio::test]
async fn serves_the_phone_page() {
    let relay = start(settings()).await;
    let page = http(relay.addr, "GET", "/m/", &[], "").await;
    assert_eq!(page.status, 200);
    assert_eq!(
        page.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    assert!(
        page.header("content-security-policy")
            .is_some_and(|csp| csp.contains("frame-ancestors 'none'"))
    );
    assert_eq!(page.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(page.header("x-content-type-options"), Some("nosniff"));

    let script = page
        .body
        .split("/assets/")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap();
    let asset = http(relay.addr, "GET", &format!("/assets/{script}"), &[], "").await;
    assert_eq!(asset.status, 200);
    assert!(asset.header("cache-control").unwrap().contains("immutable"));

    for path in [
        "/assets/..%2Fmobile.html",
        "/assets/.hidden",
        "/index.html",
        "/",
    ] {
        assert_eq!(
            http(relay.addr, "GET", path, &[], "").await.status,
            404,
            "{path}"
        );
    }
}

#[test]
fn trusted_proxies_set_the_client_address() {
    use axum::http::HeaderMap;

    let peer: SocketAddr = "127.0.0.1:5000".parse().unwrap();
    let mut headers = HeaderMap::new();
    headers.append(
        "x-forwarded-for",
        "198.51.100.1, 203.0.113.9".parse().unwrap(),
    );
    assert_eq!(
        crate::http::client_ip(peer, &headers, true),
        "203.0.113.9".parse::<std::net::IpAddr>().unwrap()
    );
    assert_eq!(crate::http::client_ip(peer, &headers, false), peer.ip());
    headers.append("x-forwarded-for", "garbage".parse().unwrap());
    assert_eq!(crate::http::client_ip(peer, &headers, true), peer.ip());
}

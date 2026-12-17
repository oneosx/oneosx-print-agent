use std::net::{Ipv4Addr, SocketAddr};

use axum::body::Body;
use axum::http::{Request, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::ServiceStatus;
use crate::access::ApprovedOrigin;
use crate::clock;
use crate::ids;
use crate::model::PrinterState;
use crate::testing::{FakeSystem, TestAgent, eventually, within};

const PRINTER: &str = "Gprinter GP-1134T";
const APPROVED: &str = "https://oneosx.com";

async fn agent() -> TestAgent {
    TestAgent::start(FakeSystem::new(&[(PRINTER, PrinterState::Ready)])).await
}

fn approve(t: &TestAgent, origin: &str) {
    t.agent
        .inner()
        .update_config(|c| {
            c.origins.push(ApprovedOrigin {
                origin: origin.to_owned(),
                approved_at: clock::now(),
            });
            Ok(())
        })
        .unwrap();
}

fn pair(t: &TestAgent, name: &str) -> (String, Device) {
    let inner = t.agent.inner();
    let (code, _) = inner.issue_pairing_code().unwrap();
    inner.pair(&code, Some(name)).unwrap()
}

/// A request from this computer (loopback peer, IP literal Host).
fn local(method: Method, uri: &str) -> axum::http::request::Builder {
    from(method, uri, Ipv4Addr::LOCALHOST)
}

fn from(method: Method, uri: &str, peer: Ipv4Addr) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:19100")
        .extension(ConnectInfo(SocketAddr::from((peer, 50_000))))
}

fn json_body(builder: axum::http::request::Builder, body: &Value) -> Request<Body> {
    builder
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn empty(builder: axum::http::request::Builder) -> Request<Body> {
    builder.body(Body::empty()).unwrap()
}

async fn send(router: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()))
    };
    (status, headers, value)
}

fn raw_job(data: &[u8]) -> Value {
    use base64::Engine as _;
    json!({"content": {"type": "raw", "data": base64::engine::general_purpose::STANDARD.encode(data)}})
}

#[tokio::test]
async fn health_identifies_service() {
    let t = agent().await;
    let (status, _, body) = send(&t.router(), empty(local(Method::GET, "/api/v1/health"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "name": "oneosx-print-agent", "version": crate::VERSION, "api": "v1" })
    );
}

#[tokio::test]
async fn public_endpoints_mirror_any_origin_without_wildcard() {
    let t = agent().await;
    let router = t.router();
    let request =
        local(Method::GET, "/api/v1/health").header(header::ORIGIN, "https://anyone.example");
    let (_, headers, _) = send(&router, empty(request)).await;
    assert_eq!(
        headers[ACCESS_CONTROL_ALLOW_ORIGIN],
        "https://anyone.example"
    );

    let preflight = local(Method::OPTIONS, "/api/v1/authorize")
        .header(header::ORIGIN, "https://anyone.example")
        .header(ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header("access-control-request-private-network", "true");
    let (status, headers, _) = send(&router, empty(preflight)).await;
    assert!(status.is_success());
    assert_eq!(
        headers[ACCESS_CONTROL_ALLOW_ORIGIN],
        "https://anyone.example"
    );
    assert_eq!(headers[ACCESS_CONTROL_ALLOW_PRIVATE_NETWORK], "true");
    assert_eq!(
        headers[ACCESS_CONTROL_ALLOW_HEADERS],
        "content-type, authorization"
    );
}

#[tokio::test]
async fn protected_endpoints_mirror_only_approved_origins() {
    let t = agent().await;
    approve(&t, APPROVED);
    let router = t.router();

    let request = local(Method::GET, "/api/v1/printers").header(header::ORIGIN, APPROVED);
    let (status, headers, body) = send(&router, empty(request)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[ACCESS_CONTROL_ALLOW_ORIGIN], APPROVED);
    assert_eq!(body["printers"][0]["name"], PRINTER);

    let request = local(Method::GET, "/api/v1/printers").header(header::ORIGIN, "https://evil.com");
    let (status, headers, body) = send(&router, empty(request)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "origin_not_authorized");
    assert!(!headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN));

    for (origin, allowed) in [(APPROVED, true), ("https://evil.com", false)] {
        let preflight = local(Method::OPTIONS, "/api/v1/jobs/job_x")
            .header(header::ORIGIN, origin)
            .header(ACCESS_CONTROL_REQUEST_METHOD, "DELETE");
        let (status, headers, _) = send(&router, empty(preflight)).await;
        assert!(status.is_success());
        assert_eq!(
            headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN),
            allowed,
            "{origin}"
        );
        assert_ne!(
            headers
                .get(ACCESS_CONTROL_ALLOW_ORIGIN)
                .map(|v| v.as_bytes()),
            Some(&b"*"[..])
        );
    }
}

#[tokio::test]
async fn unknown_path_returns_error_code_without_cors() {
    let t = agent().await;
    let request = local(Method::GET, "/api/v1/nope").header(header::ORIGIN, APPROVED);
    let (status, headers, body) = send(&t.router(), empty(request)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN));
    assert_eq!(body["error"]["code"], "not_found");
    let (status, _, body) = send(&t.router(), empty(local(Method::PUT, "/api/v1/jobs"))).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(body["error"]["code"], "bad_request");
}

#[tokio::test]
async fn dns_rebinding_host_is_forbidden() {
    let t = agent().await;
    let (token, _) = pair(&t, "Phone");
    let request = Request::get("/api/v1/printers")
        .header(header::HOST, "attacker.example:19100")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 1))))
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(&t.router(), request).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "forbidden_host");
}

#[tokio::test]
async fn http_printers_never_reveal_addresses() {
    let t = agent().await;
    let (token, _) = pair(&t, "Phone");
    t.agent
        .add_network_printer(crate::NewNetworkPrinter {
            name: "Net".to_owned(),
            host: "192.0.2.10".to_owned(),
            port: None,
            protocol: None,
            path: None,
            profile: None,
        })
        .unwrap();
    let request = from(
        Method::GET,
        "/api/v1/printers",
        Ipv4Addr::new(192, 168, 1, 9),
    )
    .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let (status, _, body) = send(&t.router(), empty(request)).await;
    assert_eq!(status, StatusCode::OK);
    let printers = body["printers"].as_array().unwrap();
    assert_eq!(printers.len(), 2);
    assert!(
        printers.iter().all(|p| p.get("address").is_none()),
        "{body}"
    );
    assert!(!body.to_string().contains("192.0.2.10"));
    assert_eq!(printers[0]["isDefault"], true);
    assert!(printers[0].get("protocol").is_none());
    assert_eq!(printers[1]["kind"], "network");
    assert_eq!(printers[1]["protocol"], "raw");
}

#[tokio::test]
async fn authorize_endpoint_preconditions() {
    let t = agent().await;
    approve(&t, APPROVED);
    let router = t.router();
    let (status, _, body) = send(&router, empty(local(Method::POST, "/api/v1/authorize"))).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("bad_request"))
    );

    let lan = from(
        Method::POST,
        "/api/v1/authorize",
        Ipv4Addr::new(192, 168, 1, 9),
    )
    .header(header::ORIGIN, APPROVED);
    let (status, _, body) = send(&router, empty(lan)).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("origin_not_authorized"))
    );

    let approved = local(Method::POST, "/api/v1/authorize").header(header::ORIGIN, APPROVED);
    let (status, headers, body) = send(&router, empty(approved)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"authorized": true}));
    assert_eq!(headers[ACCESS_CONTROL_ALLOW_ORIGIN], APPROVED);
}

#[tokio::test]
async fn authorize_endpoint_waits_for_the_desktop() {
    let t = agent().await;
    let router = t.router();
    let request =
        local(Method::POST, "/api/v1/authorize").header(header::ORIGIN, "http://localhost:5173");
    let pending = tokio::spawn(async move { send(&router, empty(request)).await });
    let inner = t.agent.inner();
    eventually("the prompt", || !inner.origin_requests().is_empty()).await;
    let id = inner.origin_requests()[0].id.clone();
    t.agent.answer_origin_request(&id, false).unwrap();
    let (status, _, body) = within(pending).await.unwrap();
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "origin_denied");
}

#[tokio::test]
async fn pair_endpoint_issues_a_token_once() {
    let t = agent().await;
    let (code, _) = t.agent.inner().issue_pairing_code().unwrap();
    let router = t.router();
    let lan = || from(Method::POST, "/api/v1/pair", Ipv4Addr::new(192, 168, 1, 9));
    let body = json!({"code": code, "deviceName": "iPhone 15"});
    let (status, _, paired) = send(&router, json_body(lan(), &body)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(paired["token"].as_str().unwrap().len(), 43);
    assert_eq!(paired["device"]["name"], "iPhone 15");
    assert!(paired["device"]["id"].as_str().unwrap().starts_with("dev_"));

    let (status, _, again) = send(&router, json_body(lan(), &body)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(again["error"]["code"], "pairing_code_invalid");

    // The token works for protected endpoints.
    let request = lan().method(Method::GET).uri("/api/v1/jobs").header(
        header::AUTHORIZATION,
        format!("Bearer {}", paired["token"].as_str().unwrap()),
    );
    let (status, _, jobs) = send(&router, empty(request)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(jobs, json!({"jobs": []}));
}

#[tokio::test]
async fn job_lifecycle_over_http_with_idempotent_replay() {
    let t = agent().await;
    let (token, device) = pair(&t, "Phone");
    let router = t.router();
    let auth = format!("Bearer {token}");
    let post = || local(Method::POST, "/api/v1/jobs").header(header::AUTHORIZATION, &auth);
    let mut body = raw_job(b"PRINT 1\r\n");
    body["idempotencyKey"] = json!("order-42");
    body["documentName"] = json!("Waybill SF123");

    let (status, _, created) = send(&router, json_body(post(), &body)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["state"], "queued");
    assert_eq!(created["printer"], ids::system_printer_id(PRINTER));
    assert_eq!(
        created["source"],
        json!({"kind": "device", "deviceId": device.id, "deviceName": "Phone"})
    );
    let id = created["id"].as_str().unwrap().to_owned();

    let (status, _, replay) = send(&router, json_body(post(), &body)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replay["id"], id.as_str());

    let inner = t.agent.inner();
    eventually("printed", || {
        inner.job(&id).is_some_and(|r| r.state == JobState::Printed)
    })
    .await;
    assert_eq!(t.fake.sent().len(), 1);

    let get =
        local(Method::GET, &format!("/api/v1/jobs/{id}")).header(header::AUTHORIZATION, &auth);
    let (status, _, record) = send(&router, empty(get)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(record["state"], "printed");

    let delete =
        local(Method::DELETE, &format!("/api/v1/jobs/{id}")).header(header::AUTHORIZATION, &auth);
    let (status, _, body) = send(&router, empty(delete)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "job_not_cancelable");

    // Another device cannot see the job.
    let (other, _) = pair(&t, "Other");
    let other_auth = format!("Bearer {other}");
    let get = local(Method::GET, &format!("/api/v1/jobs/{id}"))
        .header(header::AUTHORIZATION, &other_auth);
    let (status, _, body) = send(&router, empty(get)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "job_not_found");
    let delete = local(Method::DELETE, &format!("/api/v1/jobs/{id}"))
        .header(header::AUTHORIZATION, &other_auth);
    assert_eq!(send(&router, empty(delete)).await.0, StatusCode::NOT_FOUND);
    let list = local(Method::GET, "/api/v1/jobs").header(header::AUTHORIZATION, &other_auth);
    assert_eq!(send(&router, empty(list)).await.2, json!({"jobs": []}));
    let list = local(Method::GET, "/api/v1/jobs").header(header::AUTHORIZATION, &auth);
    assert_eq!(
        send(&router, empty(list)).await.2["jobs"][0]["id"],
        id.as_str()
    );
}

#[tokio::test]
async fn request_validation_errors() {
    let t = agent().await;
    approve(&t, APPROVED);
    let router = t.router();
    let post = || local(Method::POST, "/api/v1/jobs").header(header::ORIGIN, APPROVED);

    let mut unknown = raw_job(b"x");
    unknown["colour"] = json!(true);
    let (status, _, body) = send(&router, json_body(post(), &unknown)).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("bad_request"))
    );

    let text = post()
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from(raw_job(b"x").to_string()))
        .unwrap();
    let (status, _, body) = send(&router, text).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("bad_request"))
    );

    let bad = json!({"content": {"type": "raw", "data": "%%%"}});
    let (status, _, body) = send(&router, json_body(post(), &bad)).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_base64"))
    );

    let mut timeout = raw_job(b"x");
    timeout["wait"] = json!(true);
    timeout["timeoutMs"] = json!(999);
    assert_eq!(
        send(&router, json_body(post(), &timeout)).await.0,
        StatusCode::BAD_REQUEST
    );

    let huge = post()
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(vec![b' '; MAX_JOB_BODY_BYTES + 1]))
        .unwrap();
    let (status, _, body) = send(&router, huge).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::PAYLOAD_TOO_LARGE, Some("payload_too_large"))
    );

    let mut missing = raw_job(b"x");
    missing["printer"] = json!("sys-000000000000");
    let (status, _, body) = send(&router, json_body(post(), &missing)).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("printer_not_found"))
    );
    assert!(t.agent.jobs().is_empty());
}

#[tokio::test]
async fn wait_returns_the_outcome() {
    let t = agent().await;
    approve(&t, APPROVED);
    let router = t.router();
    let mut body = raw_job(b"x");
    body["wait"] = json!(true);
    let post = || local(Method::POST, "/api/v1/jobs").header(header::ORIGIN, APPROVED);
    let (status, _, record) = send(&router, json_body(post(), &body)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(record["state"], "printed");
    assert_eq!(
        record["source"],
        json!({"kind": "origin", "origin": APPROVED})
    );

    t.fake.set_state(PRINTER, PrinterState::Offline);
    let (status, _, error) = send(&router, json_body(post(), &body)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error["error"]["code"], "printer_offline");
    assert_eq!(t.fake.sent().len(), 1);
}

#[tokio::test]
async fn wait_timeout_expires_the_queued_job() {
    let t = agent().await;
    approve(&t, APPROVED);
    t.fake.block(PRINTER);
    let blocker = t
        .agent
        .submit(
            serde_json::from_value(raw_job(b"first")).unwrap(),
            Source::Local,
        )
        .unwrap();
    eventually("printer busy", || t.fake.is_sending(PRINTER)).await;

    let mut body = raw_job(b"second");
    body["wait"] = json!(true);
    body["timeoutMs"] = json!(1000);
    let post = local(Method::POST, "/api/v1/jobs").header(header::ORIGIN, APPROVED);
    let (status, _, error) = send(&t.router(), json_body(post, &body)).await;
    assert_eq!(status, StatusCode::REQUEST_TIMEOUT);
    assert_eq!(error["error"]["code"], "wait_timeout");

    let jobs = t.agent.jobs();
    let expired = jobs.iter().find(|j| j.id != blocker.id).unwrap();
    assert_eq!(expired.state, JobState::Expired);
    assert_eq!(expired.error.as_ref().unwrap().code, ErrorCode::WaitTimeout);

    t.fake.unblock_all();
    eventually("first job done", || t.fake.sent().len() == 1).await;
    let later = t
        .agent
        .submit(
            serde_json::from_value(raw_job(b"third")).unwrap(),
            Source::Local,
        )
        .unwrap();
    eventually("third job done", || {
        t.agent
            .inner()
            .job(&later.id)
            .is_some_and(|r| r.state.is_terminal())
    })
    .await;
    let sent: Vec<_> = t.fake.sent().into_iter().map(|s| s.data).collect();
    assert_eq!(
        sent,
        [b"first".to_vec(), b"third".to_vec()],
        "the expired job must never print"
    );
}

#[tokio::test]
async fn cancel_ends_a_waiting_request_with_job_canceled() {
    let t = agent().await;
    approve(&t, APPROVED);
    t.fake.block(PRINTER);
    t.agent
        .submit(
            serde_json::from_value(raw_job(b"first")).unwrap(),
            Source::Local,
        )
        .unwrap();
    eventually("printer busy", || t.fake.is_sending(PRINTER)).await;

    let mut body = raw_job(b"second");
    body["wait"] = json!(true);
    let router = t.router();
    let post = local(Method::POST, "/api/v1/jobs").header(header::ORIGIN, APPROVED);
    let waiting = tokio::spawn(async move { send(&router, json_body(post, &body)).await });
    eventually("the waiting job", || t.agent.jobs().len() == 2).await;
    let id = t.agent.jobs()[0].id.clone();

    let delete =
        local(Method::DELETE, &format!("/api/v1/jobs/{id}")).header(header::ORIGIN, APPROVED);
    let (status, _, record) = send(&t.router(), empty(delete)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(record["state"], "canceled");
    assert_eq!(record["error"]["code"], "job_canceled");

    let (status, _, error) = within(waiting).await.unwrap();
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["error"]["code"], "job_canceled");
}
#[tokio::test]
async fn client_disconnect_cancels_the_queued_job() {
    let t = agent().await;
    approve(&t, APPROVED);
    t.fake.block(PRINTER);
    t.agent
        .submit(
            serde_json::from_value(raw_job(b"first")).unwrap(),
            Source::Local,
        )
        .unwrap();
    eventually("printer busy", || t.fake.is_sending(PRINTER)).await;

    let mut body = raw_job(b"second");
    body["wait"] = json!(true);
    let post = local(Method::POST, "/api/v1/jobs").header(header::ORIGIN, APPROVED);
    let request = t.router().oneshot(json_body(post, &body));
    let task = tokio::spawn(request);
    eventually("the waiting job", || t.agent.jobs().len() == 2).await;
    // Dropping the handler future is what hyper does when the peer goes away.
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());

    let canceled = t.agent.jobs().remove(0);
    assert_eq!(canceled.state, JobState::Canceled);
    assert_eq!(canceled.error.unwrap().code, ErrorCode::ClientDisconnected);
    t.fake.unblock_all();
    eventually("first job done", || t.fake.sent().len() == 1).await;
}

/// Reads SSE frames until one complete event (terminated by a blank line).
async fn next_sse(body: &mut Body, buffer: &mut String) -> String {
    loop {
        if let Some(end) = buffer.find("\n\n") {
            let event = buffer[..end].to_owned();
            buffer.drain(..end + 2);
            return event;
        }
        let frame = within(body.frame()).await.unwrap().unwrap();
        if let Ok(data) = frame.into_data() {
            buffer.push_str(std::str::from_utf8(&data).unwrap());
        }
    }
}

fn sse_json(event: &str, name: &str) -> Value {
    let mut lines = event.lines();
    assert_eq!(
        lines.next(),
        Some(format!("event: {name}").as_str()),
        "{event}"
    );
    let data = lines.next().unwrap().strip_prefix("data: ").unwrap();
    serde_json::from_str(data).unwrap()
}

#[tokio::test]
async fn event_stream_delivers_only_the_callers_jobs() {
    let t = agent().await;
    let (mine, me) = pair(&t, "Mine");
    let (_, other) = pair(&t, "Other");
    let request = local(Method::GET, "/api/v1/events")
        .header(header::AUTHORIZATION, format!("Bearer {mine}"));
    let response = t.router().oneshot(empty(request)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let mut body = response.into_body();
    let mut buffer = String::new();

    let snapshot = sse_json(&next_sse(&mut body, &mut buffer).await, "printers");
    assert_eq!(snapshot["printers"][0]["name"], PRINTER);

    let device = |d: &Device| Source::Device {
        device_id: d.id.clone(),
        device_name: d.name.clone(),
    };
    let theirs = t
        .agent
        .submit(
            serde_json::from_value(raw_job(b"theirs")).unwrap(),
            device(&other),
        )
        .unwrap();
    let ours = t
        .agent
        .submit(
            serde_json::from_value(raw_job(b"ours")).unwrap(),
            device(&me),
        )
        .unwrap();
    let mut seen = Vec::new();
    while seen.last().is_none_or(|state: &Value| state != "printed") {
        let job = sse_json(&next_sse(&mut body, &mut buffer).await, "job");
        assert_eq!(
            job["id"],
            ours.id.as_str(),
            "only the caller's jobs; not {}",
            theirs.id
        );
        seen.push(job["state"].clone());
    }
    assert_eq!(seen, ["queued", "sending", "submitted", "printed"]);

    // Revoking the device ends its stream.
    t.agent.revoke_device(&me.id).unwrap();
    let rest = within(body.collect()).await.unwrap().to_bytes();
    assert!(!String::from_utf8_lossy(&rest).contains("event: job"));
}

#[tokio::test]
async fn event_streams_end_when_the_listener_stops() {
    let t = agent().await;
    let (token, _) = pair(&t, "Phone");
    let request = local(Method::GET, "/api/v1/events")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let mut body = t
        .router()
        .oneshot(empty(request))
        .await
        .unwrap()
        .into_body();
    let mut buffer = String::new();
    next_sse(&mut body, &mut buffer).await;
    t.stop_streams();
    within(body.collect()).await.unwrap();
}

#[tokio::test]
async fn static_pages() {
    let t = agent().await;
    let router = t.router();
    let (status, headers, _) = send(&router, empty(local(Method::GET, "/"))).await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(headers[header::LOCATION], "/m/");
    for path in ["/m", "/m/"] {
        let (status, headers, body) = send(&router, empty(local(Method::GET, path))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(body, "<!doctype html>phone");
    }
    let (status, headers, _) = send(&router, empty(local(Method::GET, "/assets/app.js"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "text/javascript");
    for path in [
        "/assets/missing.js",
        "/assets/..%2Fmobile.html",
        "/assets/.env",
    ] {
        let (status, _, body) = send(&router, empty(local(Method::GET, path))).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(body["error"]["code"], "not_found");
    }
}

#[tokio::test]
async fn lan_toggle_rebinds_on_the_same_port() {
    let t = agent().await;
    let ServiceStatus::Running {
        port, lan: false, ..
    } = t.agent.service()
    else {
        panic!("service not running: {:?}", t.agent.service())
    };
    let mut events = t.agent.subscribe();
    let settings = t
        .agent
        .update_settings(crate::SettingsUpdate {
            lan_enabled: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(settings.lan_enabled);
    let ServiceStatus::Running {
        port: lan_port,
        lan: true,
        ..
    } = t.agent.service()
    else {
        panic!("service not running on the LAN: {:?}", t.agent.service())
    };
    assert_eq!(lan_port, port);
    let mut kinds = Vec::new();
    while let Ok(event) = events.try_recv() {
        kinds.push(serde_json::to_value(event).unwrap()["type"].clone());
    }
    assert_eq!(kinds, ["settings", "service"]);

    // The new listener serves requests.
    let mut stream = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(
        &mut stream,
        b"GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    let mut response = Vec::new();
    within(tokio::io::AsyncReadExt::read_to_end(
        &mut stream,
        &mut response,
    ))
    .await
    .unwrap();
    assert!(String::from_utf8_lossy(&response).contains("oneosx-print-agent"));

    t.agent
        .update_settings(crate::SettingsUpdate {
            lan_enabled: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        matches!(t.agent.service(), ServiceStatus::Running { port: p, lan: false, .. } if p == port)
    );
    // Persisted for the next start.
    let saved = std::fs::read_to_string(t.dir.path().join("config.json")).unwrap();
    assert!(saved.contains("\"lanEnabled\": false"));
}

#[tokio::test]
async fn closing_the_socket_cancels_the_waiting_job() {
    let t = agent().await;
    approve(&t, APPROVED);
    let ServiceStatus::Running { port, .. } = t.agent.service() else {
        panic!("service not running")
    };
    t.fake.block(PRINTER);
    t.agent
        .submit(
            serde_json::from_value(raw_job(b"first")).unwrap(),
            Source::Local,
        )
        .unwrap();
    eventually("printer busy", || t.fake.is_sending(PRINTER)).await;

    let mut body = raw_job(b"second");
    body["wait"] = json!(true);
    let body = body.to_string();
    let request = format!(
        "POST /api/v1/jobs HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {APPROVED}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut stream, request.as_bytes())
        .await
        .unwrap();
    eventually("the waiting job", || t.agent.jobs().len() == 2).await;
    drop(stream);

    eventually("the job to be canceled", || {
        t.agent.jobs()[0].state == JobState::Canceled
    })
    .await;
    assert_eq!(
        t.agent.jobs()[0].error.as_ref().unwrap().code,
        ErrorCode::ClientDisconnected
    );
}

#[tokio::test]
async fn capabilities_endpoint_returns_printer_capabilities() {
    let t = agent().await;
    let (token, _) = pair(&t, "Phone");
    let router = t.router();
    let id = ids::system_printer_id(PRINTER);
    let get = |path: &str| {
        local(Method::GET, path).header(header::AUTHORIZATION, format!("Bearer {token}"))
    };
    let (status, _, body) = send(
        &router,
        empty(get(&format!("/api/v1/printers/{id}/capabilities"))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["documents"], true);
    assert_eq!(body["defaultPaper"], "a4");
    assert_eq!(body["customPaper"], true);
    assert_eq!(body["papers"][0]["id"], "a4");
    assert_eq!(body["papers"][0]["widthMm"], 210.0);
    assert_eq!(body["trays"][0]["id"], "auto");
    assert_eq!(body["duplex"], true);
    assert_eq!(body["color"], true);
    assert_eq!(body["dpi"], 300);

    let (status, _, body) = send(
        &router,
        empty(get("/api/v1/printers/sys-missing/capabilities")),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "printer_not_found");

    let network = t
        .agent
        .add_network_printer(crate::NewNetworkPrinter {
            name: "Net".to_owned(),
            host: "192.0.2.10".to_owned(),
            port: None,
            protocol: None,
            path: None,
            profile: None,
        })
        .unwrap();
    let (status, _, body) = send(
        &router,
        empty(get(&format!(
            "/api/v1/printers/{}/capabilities",
            network.id
        ))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["documents"], false);
    assert_eq!(body["papers"], json!([]));

    // Protected like the printer list, including CORS.
    let unapproved = local(Method::GET, &format!("/api/v1/printers/{id}/capabilities"))
        .header(header::ORIGIN, "https://evil.com");
    let (status, headers, body) = send(&router, empty(unapproved)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "origin_not_authorized");
    assert!(!headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN));
}

#[tokio::test]
async fn document_jobs_over_http_resolve_options_and_wait_for_printing() {
    use base64::Engine as _;
    let t = agent().await;
    approve(&t, APPROVED);
    let router = t.router();
    let post = || local(Method::POST, "/api/v1/jobs").header(header::ORIGIN, APPROVED);
    let pdf = crate::document::test_page_pdf();
    let body = json!({
        "content": {
            "type": "pdf",
            "data": base64::engine::general_purpose::STANDARD.encode(&pdf),
        },
        "copies": 2,
        "documentName": "Manual",
        "options": {
            "paper": "a4",
            "orientation": "landscape",
            "duplex": "long_edge",
            "color": "color",
            "scale": "fit",
            "pages": "1",
            "tray": "auto"
        },
        "wait": true
    });
    let (status, _, record) = send(&router, json_body(post(), &body)).await;
    assert_eq!(status, StatusCode::CREATED, "{record}");
    assert_eq!(record["state"], "printed");
    assert_eq!(record["contentType"], "pdf");
    assert_eq!(record["documentName"], "Manual");
    assert_eq!(record["pages"], 1);
    assert_eq!(record["tracking"], false);
    let documents = t.fake.documents();
    assert_eq!(documents.len(), 1);
    assert_eq!(documents[0].1, "Manual");
    assert!(matches!(documents[0].2, crate::system::Document::Pdf(_)));
    assert_eq!(documents[0].3.copies, 2);
    assert_eq!(
        documents[0].3.paper,
        crate::system::PaperChoice::Id("a4".to_owned())
    );
    assert_eq!(documents[0].3.pages, Some(std::iter::once(1..=1).collect()));

    let mut unsupported = body.clone();
    unsupported["options"]["paper"] = json!("a3");
    let (status, _, error) = send(&router, json_body(post(), &unsupported)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "unsupported_option");

    let mut bad_option = body.clone();
    bad_option["content"] = json!({"type": "raw", "data": "QQ=="});
    let (status, _, error) = send(&router, json_body(post(), &bad_option)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "bad_request");

    let mut bad_range = body.clone();
    bad_range["options"]["pages"] = json!("3-2");
    let (status, _, error) = send(&router, json_body(post(), &bad_range)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "invalid_page_range");

    let mut invalid_pdf = body.clone();
    invalid_pdf["content"] = json!({
        "type": "pdf",
        "data": base64::engine::general_purpose::STANDARD.encode(b"not a pdf"),
    });
    let (status, _, error) = send(&router, json_body(post(), &invalid_pdf)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "invalid_document");
    assert_eq!(t.agent.jobs().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn wait_waits_for_the_tracked_spooler_job() {
    let t = agent().await;
    approve(&t, APPROVED);
    t.fake.script_job_states(
        1,
        [
            crate::system::SpoolerJob::Present {
                status: vec![crate::model::SpoolerJobStatus::Printing],
                printed: false,
                deleting: false,
            },
            crate::system::SpoolerJob::Present {
                status: Vec::new(),
                printed: true,
                deleting: false,
            },
        ],
    );
    let mut body = raw_job(b"x");
    body["wait"] = json!(true);
    let post = local(Method::POST, "/api/v1/jobs").header(header::ORIGIN, APPROVED);
    let (status, _, record) = send(&t.router(), json_body(post, &body)).await;
    assert_eq!(status, StatusCode::CREATED, "{record}");
    assert_eq!(record["state"], "printed");
    assert_eq!(record["tracking"], false);
}

#[tokio::test]
async fn jobs_accept_bodies_larger_than_16_mib() {
    let t = agent().await;
    approve(&t, APPROVED);
    let json = raw_job(b"x").to_string();
    let mut body = vec![b' '; MAX_BODY_BYTES + 1];
    body.extend_from_slice(json.as_bytes());
    let request = local(Method::POST, "/api/v1/jobs")
        .header(header::ORIGIN, APPROVED)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    let (status, _, record) = send(&t.router(), request).await;
    assert_eq!(status, StatusCode::CREATED, "{record}");
    eventually("the job to be sent", || t.fake.sent().len() == 1).await;

    let mut huge = vec![b' '; MAX_JOB_BODY_BYTES + 1];
    huge.extend_from_slice(json.as_bytes());
    let request = local(Method::POST, "/api/v1/jobs")
        .header(header::ORIGIN, APPROVED)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(huge))
        .unwrap();
    let (status, _, error) = send(&t.router(), request).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(error["error"]["code"], "payload_too_large");
}

/// A request as the Bluetooth service dispatches it: unspecified peer,
/// `Host: localhost`.
fn over_bluetooth(method: Method, uri: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "localhost")
        .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))))
}

#[tokio::test]
async fn bluetooth_peers_need_a_token_even_with_an_approved_origin() {
    let t = agent().await;
    approve(&t, APPROVED);
    let router = t.router();
    let (status, _, body) = send(
        &router,
        empty(over_bluetooth(Method::GET, "/api/v1/printers").header(header::ORIGIN, APPROVED)),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");

    let (status, _, body) = send(
        &router,
        empty(over_bluetooth(Method::POST, "/api/v1/authorize").header(header::ORIGIN, APPROVED)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "origin_not_authorized");

    let (token, _) = pair(&t, "Phone");
    let (status, _, body) = send(
        &router,
        empty(
            over_bluetooth(Method::GET, "/api/v1/printers")
                .header(header::AUTHORIZATION, format!("Bearer {token}")),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["printers"][0]["name"], PRINTER);
}

#[tokio::test]
async fn phones_pair_and_print_over_bluetooth_without_lan() {
    let t = agent().await;
    assert_eq!(
        t.agent.create_pairing().unwrap_err().code,
        ErrorCode::LanDisabled
    );
    t.agent
        .update_settings(crate::SettingsUpdate {
            bluetooth_enabled: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    let pairing = t.agent.create_pairing().unwrap();
    assert_eq!(pairing.url, None);
    let name = t.bluetooth.name().unwrap();
    assert_eq!(pairing.bluetooth_name.as_deref(), Some(name.as_str()));
    let json = serde_json::to_value(&pairing).unwrap();
    assert!(json.get("url").is_none(), "{json}");
    assert_eq!(json["bluetoothName"], name.as_str());

    // The service dispatches into the same router as HTTP.
    let router = t.bluetooth.router().unwrap();
    let (status, _, paired) = send(
        &router,
        json_body(
            over_bluetooth(Method::POST, "/api/v1/pair"),
            &json!({"code": pairing.code, "deviceName": "Android"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{paired}");
    let token = paired["token"].as_str().unwrap();
    let mut body = raw_job(b"over the air");
    body["wait"] = json!(true);
    let (status, _, record) = send(
        &router,
        json_body(
            over_bluetooth(Method::POST, "/api/v1/jobs")
                .header(header::AUTHORIZATION, format!("Bearer {token}")),
            &body,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{record}");
    assert_eq!(record["source"]["deviceName"], "Android");
    assert_eq!(t.fake.sent()[0].data, b"over the air");
}

fn design_template() -> Value {
    json!({
        "version": 1,
        "page": {"widthMm": 60, "heightMm": 40},
        "elements": [{
            "type": "text", "id": "t", "xMm": 1, "yMm": 1,
            "widthMm": 20, "heightMm": 5, "text": "{{name}}"
        }]
    })
}

#[tokio::test]
async fn design_is_for_approved_pages_only() {
    let t = agent().await;
    approve(&t, APPROVED);
    let router = t.router();
    let body = json!({});

    let stranger = local(Method::POST, "/api/v1/design").header(header::ORIGIN, "https://evil.com");
    let (status, headers, error) = send(&router, json_body(stranger, &body)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error["error"]["code"], "origin_not_authorized");
    assert!(!headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN));

    // Paired devices have a token but are not web pages.
    let (token, _) = pair(&t, "Phone");
    let device = local(Method::POST, "/api/v1/design")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let (status, _, error) = send(&router, json_body(device, &body)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error["error"]["code"], "origin_not_authorized");

    let bad = local(Method::POST, "/api/v1/design").header(header::ORIGIN, APPROVED);
    let (status, _, error) = send(&router, json_body(bad, &json!({"page": 1}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "bad_request");
    assert_eq!(t.agent.design_request(), None);

    for (origin, allowed) in [(APPROVED, true), ("https://evil.com", false)] {
        let preflight = local(Method::OPTIONS, "/api/v1/design")
            .header(header::ORIGIN, origin)
            .header(ACCESS_CONTROL_REQUEST_METHOD, "POST");
        let (status, headers, _) = send(&router, empty(preflight)).await;
        assert!(status.is_success());
        assert_eq!(
            headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN),
            allowed,
            "{origin}"
        );
    }
}

#[tokio::test]
async fn design_waits_for_the_saved_template() {
    let t = agent().await;
    approve(&t, APPROVED);
    let router = t.router();
    let post = local(Method::POST, "/api/v1/design").header(header::ORIGIN, APPROVED);
    let body = json!({"template": design_template(), "data": {"name": "A"}, "title": "Label"});
    let waiting = tokio::spawn(async move { send(&router, json_body(post, &body)).await });
    eventually("the design request", || t.agent.design_request().is_some()).await;
    let request = t.agent.design_request().unwrap();
    assert_eq!(request.origin, APPROVED);
    assert_eq!(request.title.as_deref(), Some("Label"));

    // A second page meanwhile is told the designer is busy.
    let other = local(Method::POST, "/api/v1/design").header(header::ORIGIN, APPROVED);
    let (status, _, error) = send(&t.router(), json_body(other, &json!({}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["error"]["code"], "design_busy");

    let mut saved = design_template();
    saved["name"] = json!("Saved");
    t.agent
        .finish_design(&request.id, Some(serde_json::from_value(saved).unwrap()))
        .unwrap();
    let (status, headers, reply) = within(waiting).await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[ACCESS_CONTROL_ALLOW_ORIGIN], APPROVED);
    assert_eq!(reply["template"]["name"], "Saved");
    assert_eq!(reply["template"]["page"]["widthMm"], 60.0);

    // Canceling in the designer.
    let router = t.router();
    let post = local(Method::POST, "/api/v1/design").header(header::ORIGIN, APPROVED);
    let waiting = tokio::spawn(async move { send(&router, json_body(post, &json!({}))).await });
    eventually("the design request", || t.agent.design_request().is_some()).await;
    let id = t.agent.design_request().unwrap().id;
    t.agent.finish_design(&id, None).unwrap();
    let (status, _, error) = within(waiting).await.unwrap();
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["error"]["code"], "design_canceled");
}

#[tokio::test]
async fn closing_the_socket_ends_the_design_request() {
    let t = agent().await;
    approve(&t, APPROVED);
    let ServiceStatus::Running { port, .. } = t.agent.service() else {
        panic!("service not running")
    };
    let mut events = t.agent.subscribe();
    let body = "{}";
    let request = format!(
        "POST /api/v1/design HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {APPROVED}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut stream, request.as_bytes())
        .await
        .unwrap();
    eventually("the design request", || t.agent.design_request().is_some()).await;
    let id = t.agent.design_request().unwrap().id;
    drop(stream);

    eventually("the session to end", || t.agent.design_request().is_none()).await;
    let ended = std::iter::from_fn(|| events.try_recv().ok())
        .any(|event| event == Event::DesignEnded { id: id.clone() });
    assert!(ended);
    assert_eq!(
        t.agent.finish_design(&id, None).unwrap_err().code,
        ErrorCode::DesignCanceled
    );
}

#[tokio::test]
async fn preview_endpoint_returns_pages_without_queueing() {
    use base64::Engine as _;
    let t = agent().await;
    approve(&t, APPROVED);
    let router = t.router();
    let post = || local(Method::POST, "/api/v1/preview").header(header::ORIGIN, APPROVED);
    let pdf = crate::document::test_page_pdf();
    let body = json!({
        "content": {
            "type": "pdf",
            "data": base64::engine::general_purpose::STANDARD.encode(&pdf),
        },
        "maxPages": 5,
    });
    let (status, _, preview) = send(&router, json_body(post(), &body)).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["exact"], false);
    assert_eq!(preview["dpi"], 150);
    assert_eq!(preview["totalPages"], 1);
    assert_eq!(preview["pages"][0]["widthPx"], 1240);
    assert_eq!(preview["pages"][0]["heightPx"], 1754);
    let png = base64::engine::general_purpose::STANDARD
        .decode(preview["pages"][0]["png"].as_str().unwrap())
        .unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(t.agent.jobs().is_empty());

    // maxPages must be 1..=50.
    let mut bad = body.clone();
    bad["maxPages"] = json!(0);
    let (status, _, error) = send(&router, json_body(post(), &bad)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "bad_request");

    // Content without pages.
    let raw = json!({"content": {"type": "raw", "data": "QQ=="}});
    let (status, _, error) = send(&router, json_body(post(), &raw)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "preview_unavailable");

    // Validated like submitting.
    let mut unsupported = body.clone();
    unsupported["options"] = json!({"paper": "a3"});
    let (status, _, error) = send(&router, json_body(post(), &unsupported)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "unsupported_option");

    // Protected like the job routes: an unapproved origin is refused, an
    // approved one is mirrored on preflight.
    let evil = local(Method::POST, "/api/v1/preview").header(header::ORIGIN, "https://evil.com");
    let (status, headers, _) = send(&router, json_body(evil, &body)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN));
    let preflight = local(Method::OPTIONS, "/api/v1/preview")
        .header(header::ORIGIN, APPROVED)
        .header(ACCESS_CONTROL_REQUEST_METHOD, "POST");
    let (status, headers, _) = send(&router, empty(preflight)).await;
    assert!(status.is_success());
    assert_eq!(headers[ACCESS_CONTROL_ALLOW_ORIGIN], APPROVED);
}

#[tokio::test]
async fn thumbnail_and_output_routes_serve_the_kept_bytes() {
    use base64::Engine as _;
    let t = agent().await;
    approve(&t, APPROVED);
    let (token, _) = pair(&t, "Phone");
    let (other, _) = pair(&t, "Other");
    let router = t.router();
    let auth = format!("Bearer {token}");
    let post = || local(Method::POST, "/api/v1/jobs").header(header::AUTHORIZATION, &auth);
    let get = |uri: String, bearer: &str| {
        local(Method::GET, &uri).header(header::AUTHORIZATION, format!("Bearer {bearer}"))
    };
    async fn body_bytes(response: axum::response::Response) -> Vec<u8> {
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec()
    }

    // A PDF document: the PDF is kept as sent, page 1 as a thumbnail.
    let pdf = crate::document::test_page_pdf();
    let body = json!({
        "content": {
            "type": "pdf",
            "data": base64::engine::general_purpose::STANDARD.encode(&pdf),
        },
        "wait": true,
    });
    let (status, _, record) = send(&router, json_body(post(), &body)).await;
    assert_eq!(status, StatusCode::CREATED, "{record}");
    assert_eq!(record["state"], "printed");
    assert_eq!(record["thumbnail"], true);
    assert_eq!(record["output"]["kind"], "pdf");
    assert_eq!(record["output"]["size"], pdf.len());
    let id = record["id"].as_str().unwrap().to_owned();

    let response = router
        .clone()
        .oneshot(empty(get(format!("/api/v1/jobs/{id}/thumbnail"), &token)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let png = body_bytes(response).await;
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

    let response = router
        .clone()
        .oneshot(empty(get(format!("/api/v1/jobs/{id}/output"), &token)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/pdf");
    assert_eq!(
        response.headers()[header::CONTENT_DISPOSITION],
        format!("attachment; filename=\"{id}.pdf\"")
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(body_bytes(response).await, pdf);

    // Another device cannot see the job's thumbnail or output.
    for suffix in ["thumbnail", "output"] {
        let response = router
            .clone()
            .oneshot(empty(get(format!("/api/v1/jobs/{id}/{suffix}"), &other)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body: Value = serde_json::from_slice(&body_bytes(response).await).unwrap();
        assert_eq!(body["error"]["code"], "job_not_found");
    }

    // Raw jobs keep their command bytes, with no thumbnail.
    let (status, _, record) = send(
        &router,
        json_body(
            post(),
            &json!({"content": {"type": "raw", "data": "U0laRQ=="}, "wait": true}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{record}");
    assert!(record.get("thumbnail").is_none(), "{record}");
    assert_eq!(record["output"]["kind"], "commands");
    let raw_id = record["id"].as_str().unwrap().to_owned();
    let response = router
        .clone()
        .oneshot(empty(get(format!("/api/v1/jobs/{raw_id}/output"), &token)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert_eq!(
        response.headers()[header::CONTENT_DISPOSITION],
        format!("attachment; filename=\"{raw_id}.prn\"")
    );
    assert_eq!(body_bytes(response).await, b"SIZE");
    let response = router
        .clone()
        .oneshot(empty(get(
            format!("/api/v1/jobs/{raw_id}/thumbnail"),
            &token,
        )))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body: Value = serde_json::from_slice(&body_bytes(response).await).unwrap();
    assert_eq!(body["error"]["code"], "output_unavailable");

    // Images are kept as sent: PNG and JPEG keep their own type and name.
    let mut png_bytes = Vec::new();
    image::RgbImage::from_pixel(4, 3, image::Rgb([10, 20, 30]))
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    let mut jpeg_bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg_bytes)
        .encode_image(&image::RgbImage::from_pixel(4, 3, image::Rgb([10, 20, 30])))
        .unwrap();
    for (bytes, mime, extension) in [
        (&png_bytes, "image/png", "png"),
        (&jpeg_bytes, "image/jpeg", "jpg"),
    ] {
        let body = json!({
            "content": {
                "type": "image",
                "data": base64::engine::general_purpose::STANDARD.encode(bytes),
            },
            "wait": true,
        });
        let (status, _, record) = send(&router, json_body(post(), &body)).await;
        assert_eq!(status, StatusCode::CREATED, "{record}");
        assert_eq!(record["output"]["kind"], "image");
        let image_id = record["id"].as_str().unwrap().to_owned();
        let response = router
            .clone()
            .oneshot(empty(get(
                format!("/api/v1/jobs/{image_id}/output"),
                &token,
            )))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
        assert_eq!(
            response.headers()[header::CONTENT_DISPOSITION],
            format!("attachment; filename=\"{image_id}.{extension}\"")
        );
        assert_eq!(&body_bytes(response).await, bytes);
        let response = router
            .clone()
            .oneshot(empty(get(
                format!("/api/v1/jobs/{image_id}/thumbnail"),
                &token,
            )))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    }

    // Unknown jobs do not exist.
    for suffix in ["thumbnail", "output"] {
        let response = router
            .clone()
            .oneshot(empty(get(
                format!("/api/v1/jobs/job_missing/{suffix}"),
                &token,
            )))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body: Value = serde_json::from_slice(&body_bytes(response).await).unwrap();
        assert_eq!(body["error"]["code"], "job_not_found");
    }

    // The new routes are protected like GET /jobs/{id}: CORS only for
    // approved origins, and a token is needed from other computers.
    for suffix in ["thumbnail", "output"] {
        let uri = format!("/api/v1/jobs/{id}/{suffix}");
        let preflight = local(Method::OPTIONS, &uri)
            .header(header::ORIGIN, APPROVED)
            .header(ACCESS_CONTROL_REQUEST_METHOD, "GET");
        let (status, headers, _) = send(&router, empty(preflight)).await;
        assert!(status.is_success());
        assert_eq!(headers[ACCESS_CONTROL_ALLOW_ORIGIN], APPROVED);
        let unapproved = local(Method::GET, &uri).header(header::ORIGIN, "https://evil.com");
        let (status, headers, _) = send(&router, empty(unapproved)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(!headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN));
        let from_lan = from(Method::GET, &uri, Ipv4Addr::new(192, 168, 1, 20));
        let (status, _, body) = send(&router, empty(from_lan)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    }
}

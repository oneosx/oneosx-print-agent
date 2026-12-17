use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::Mutex;

use serde_json::{Value, json};

use super::*;
use crate::job::{JobRecord, JobRequest, Source};
use crate::model::{Media, PrinterState};
use crate::printers::{NewNetworkPrinter, PrinterKind, PrinterUpdate};
use crate::testing::{FakeSystem, TestAgent, eventually};

const TOKEN: &str = "peer-token_0123456789";
const CODE: &str = "AbCdEfGhIjKlMnOpQrStUv";
const LABEL: &str = "sys-aaaaaaaaaaaa";
const OFFICE: &str = "sys-bbbbbbbbbbbb";

/// A request the fake peer received.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    authorization: Option<String>,
    host: Option<String>,
    body: Value,
}

enum Answer {
    Json(u16, Value),
    /// Close the connection without answering.
    HangUp,
}

#[derive(Default)]
struct PeerState {
    seen: Vec<Seen>,
    printers: Vec<Value>,
    /// Every request but pairing gets 401.
    unauthorized: bool,
    /// Answers `GET /api/v1/jobs/{id}` in order; the last one repeats.
    job_states: VecDeque<Value>,
    /// `GET /api/v1/jobs/{id}` answers 404.
    forget_jobs: bool,
    /// Answers `POST /api/v1/jobs` instead of creating a job.
    refuse_jobs: Option<(u16, Value)>,
    /// Hang up after creating the next job, before answering.
    lose_next_answer: bool,
    /// Job ids by idempotency key.
    jobs: HashMap<String, String>,
}

/// Another computer's agent, as far as forwarding sees it: answers the
/// agent API over real TCP from its own threads.
struct FakePeer {
    port: u16,
    state: Arc<Mutex<PeerState>>,
}

fn printer_json(id: &str, name: &str) -> Value {
    json!({
        "id": id,
        "name": name,
        "kind": "system",
        "isDefault": false,
        "status": {"state": "ready"},
        "profile": serde_json::to_value(PrinterProfile::default()).unwrap(),
    })
}

fn error_json(code: &str, message: &str) -> Value {
    json!({"error": {"code": code, "message": message}})
}

fn remote_capabilities() -> Capabilities {
    printers::raw_capabilities(&PrinterProfile {
        media: Some(Media {
            width_mm: 60.0,
            height_mm: Some(40.0),
            gap_mm: 2.0,
        }),
        ..PrinterProfile::default()
    })
}

fn remote_preview() -> Preview {
    serde_json::from_value(json!({
        "pages": [{"widthPx": 480, "heightPx": 320, "widthMm": 60.0, "heightMm": 40.0, "png": "iVBORw0KGgo="}],
        "totalPages": 3,
        "dpi": 203,
        "exact": true,
    }))
    .unwrap()
}

impl FakePeer {
    fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(PeerState {
            printers: vec![
                printer_json(LABEL, "Label"),
                printer_json(OFFICE, "Office"),
                // Its own agent printer: never offered onwards.
                json!({"id": "net-cccccccccccc", "name": "Forwarded", "kind": "network",
                       "protocol": "agent", "isDefault": false, "status": {"state": "ready"}}),
            ],
            job_states: VecDeque::from([json!({"state": "printed"})]),
            ..PeerState::default()
        }));
        let shared = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else {
                    return;
                };
                let state = Arc::clone(&shared);
                std::thread::spawn(move || serve(stream, &state));
            }
        });
        Self { port, state }
    }

    fn link(&self) -> String {
        format!("http://127.0.0.1:{}/m/#pair={CODE}", self.port)
    }

    fn with<T>(&self, change: impl FnOnce(&mut PeerState) -> T) -> T {
        change(&mut lock(&self.state))
    }

    fn seen(&self, method: &str, path: &str) -> Vec<Seen> {
        self.with(|state| {
            state
                .seen
                .iter()
                .filter(|s| s.method == method && s.path == path)
                .cloned()
                .collect()
        })
    }
}

fn serve(mut stream: TcpStream, state: &Mutex<PeerState>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0; 16 * 1024];
    let seen = loop {
        let n = stream.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        let mut headers = [httparse::EMPTY_HEADER; 32];
        let mut request = httparse::Request::new(&mut headers);
        let Ok(httparse::Status::Complete(start)) = request.parse(&buf) else {
            continue;
        };
        let header = |name: &str| {
            request
                .headers
                .iter()
                .find(|h| h.name.eq_ignore_ascii_case(name))
                .map(|h| String::from_utf8_lossy(h.value).into_owned())
        };
        let length: usize = header("content-length").map_or(0, |v| v.parse().unwrap());
        if buf.len() < start + length {
            continue;
        }
        break Seen {
            method: request.method.unwrap().to_owned(),
            path: request.path.unwrap().to_owned(),
            authorization: header("authorization"),
            host: header("host"),
            body: if length == 0 {
                Value::Null
            } else {
                serde_json::from_slice(&buf[start..start + length]).unwrap()
            },
        };
    };
    let answer = handle(&mut lock(state), seen);
    if let Answer::Json(status, body) = answer {
        let body = body.to_string();
        let _ = write!(
            stream,
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
    }
}

fn handle(state: &mut PeerState, seen: Seen) -> Answer {
    state.seen.push(seen.clone());
    if seen.path == "/api/v1/pair" {
        return if seen.body["code"] == CODE {
            Answer::Json(200, json!({"token": TOKEN, "device": {"id": "dev_1"}}))
        } else {
            Answer::Json(403, error_json("pairing_code_invalid", "invalid code"))
        };
    }
    if state.unauthorized || seen.authorization != Some(format!("Bearer {TOKEN}")) {
        return Answer::Json(401, error_json("unauthorized", "invalid credentials"));
    }
    let path = seen.path.as_str();
    match seen.method.as_str() {
        "GET" if path == "/api/v1/printers" => {
            Answer::Json(200, json!({"printers": state.printers}))
        }
        "GET" if path.starts_with("/api/v1/printers/") && path.ends_with("/capabilities") => {
            Answer::Json(200, serde_json::to_value(remote_capabilities()).unwrap())
        }
        "POST" if path == "/api/v1/jobs" => {
            if let Some((status, body)) = state.refuse_jobs.clone() {
                return Answer::Json(status, body);
            }
            let key = seen.body["idempotencyKey"].as_str().unwrap().to_owned();
            let next = format!("job_remote{}", state.jobs.len());
            let created = !state.jobs.contains_key(&key);
            let id = state.jobs.entry(key).or_insert(next).clone();
            if std::mem::take(&mut state.lose_next_answer) {
                return Answer::HangUp;
            }
            let status = if created { 201 } else { 200 };
            Answer::Json(status, json!({"id": id, "state": "queued"}))
        }
        "GET" if path.starts_with("/api/v1/jobs/") => {
            let id = &path["/api/v1/jobs/".len()..];
            if state.forget_jobs || !state.jobs.values().any(|job| job == id) {
                return Answer::Json(404, error_json("job_not_found", "no such job"));
            }
            let mut answer = if state.job_states.len() > 1 {
                state.job_states.pop_front().unwrap()
            } else {
                state.job_states[0].clone()
            };
            answer["id"] = json!(id);
            Answer::Json(200, answer)
        }
        "POST" if path == "/api/v1/preview" => {
            Answer::Json(200, serde_json::to_value(remote_preview()).unwrap())
        }
        _ => Answer::Json(404, error_json("not_found", "no such endpoint")),
    }
}

/// Connects to `fake` and adds its printers `remote`.
async fn add(t: &TestAgent, fake: &FakePeer, remote: &[&str]) -> (String, Vec<Printer>) {
    let connection = t.agent.connect_peer(fake.link()).await.unwrap();
    let printers = t
        .agent
        .add_peer_printers(
            connection.peer.clone(),
            remote.iter().map(|id| (*id).to_owned()).collect(),
        )
        .await
        .unwrap();
    (connection.peer, printers)
}

fn job(printer: &str, content: Value) -> JobRequest {
    JobRequest {
        printer: Some(printer.to_owned()),
        content: serde_json::from_value(content).unwrap(),
        copies: None,
        idempotency_key: None,
        document_name: None,
        options: None,
    }
}

fn raw(printer: &str) -> JobRequest {
    job(printer, json!({"type": "raw", "data": "U0laRSA2MCBtbQ=="}))
}

async fn wait_state(t: &TestAgent, id: &str, state: JobState) -> JobRecord {
    let inner = t.agent.inner();
    eventually(&format!("job {id} to be {state:?}"), || {
        inner.job(id).is_some_and(|r| r.state == state)
    })
    .await;
    inner.job(id).unwrap()
}

/// Waits until the job is settled and returns it.
async fn settled(t: &TestAgent, id: &str) -> JobRecord {
    let inner = t.agent.inner();
    eventually(&format!("job {id} to settle"), || {
        inner.job(id).is_some_and(|r| r.is_settled())
    })
    .await;
    inner.job(id).unwrap()
}

fn closed_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn links_are_parsed_strictly() {
    assert_eq!(
        parse_link(&format!(" HTTP://192.168.1.20:19100/m/#pair={CODE}\n")).unwrap(),
        ("192.168.1.20".to_owned(), 19100, CODE.to_owned())
    );
    assert_eq!(
        parse_link(&format!("http://[fe80::1]:19101/m/#pair={CODE}")).unwrap(),
        ("fe80::1".to_owned(), 19101, CODE.to_owned())
    );
    for bad in [
        format!("https://192.168.1.20:19100/m/#pair={CODE}"),
        format!("http://192.168.1.20/m/#pair={CODE}"),
        format!("http://192.168.1.20:0/m/#pair={CODE}"),
        format!("http://0.0.0.0:19100/m/#pair={CODE}"),
        format!("http://printer.lan:19100/m/#pair={CODE}"),
        format!("http://192.168.1.20:19100/m#pair={CODE}"),
        format!("http://192.168.1.20:19100/m/?x=1#pair={CODE}"),
        format!("http://192.168.1.20:19100/m/#pair={CODE}&x=1"),
        "http://192.168.1.20:19100/m/#pair=short".to_owned(),
        "http://192.168.1.20:19100/m/#pair=AbCdEfGhIjKlMnOpQrSt==".to_owned(),
        "oneosx-print://pair?code=AbCdEfGhIjKlMnOpQrStUv&bt=oneosx-1234".to_owned(),
        String::new(),
    ] {
        assert_eq!(
            parse_link(&bad).unwrap_err().code,
            ErrorCode::BadRequest,
            "{bad:?}"
        );
    }
}

#[test]
fn chunked_answers_are_decoded() {
    assert_eq!(
        dechunk(b"4\r\nWiki\r\n6;x=y\r\npedia \r\n0\r\n\r\n").as_deref(),
        Some(&b"Wikipedia "[..])
    );
    assert_eq!(dechunk(b"4\r\nWik"), None);
    assert_eq!(dechunk(b"zz\r\n"), None);
}

#[test]
fn stored_peers_are_sanitized() {
    let peer = |id: &str, host: &str| PeerConfig {
        id: id.to_owned(),
        host: host.to_owned(),
        port: 19100,
        token: TOKEN.to_owned(),
        paired_at: String::new(),
    };
    let agent_printer = |id: &str, peer: &str| NetworkPrinterConfig {
        id: id.to_owned(),
        name: "Label".to_owned(),
        host: "192.168.1.99".to_owned(),
        port: 19109,
        protocol: NetworkProtocol::Agent,
        path: None,
        tls_pin: None,
        profile: fallback_profile(),
        peer: Some(peer.to_owned()),
        remote_printer: Some(LABEL.to_owned()),
    };
    let mut bad_token = peer("peer-0000000000000003", "192.168.1.30");
    bad_token.token = "a b".to_owned();
    let mut peers = vec![
        peer("peer-0000000000000001", "192.168.1.10"),
        peer("peer-0000000000000001", "192.168.1.11"),
        peer("peer-0000000000000002", "192.168.1.20"),
        peer("peer-1", "192.168.1.40"),
        bad_token,
    ];
    let mut printers = vec![
        agent_printer("net-000000000001", "peer-0000000000000001"),
        agent_printer("net-000000000002", "peer-0000000000000009"),
        agent_printer("net-000000000003", "peer-0000000000000003"),
    ];
    sanitize(&mut peers, &mut printers);
    // Duplicates, malformed entries and peers without printers go; agent
    // printers without their peer too, the others take its address.
    assert_eq!(peers, vec![peer("peer-0000000000000001", "192.168.1.10")]);
    assert_eq!(printers.len(), 1);
    assert_eq!(printers[0].id, "net-000000000001");
    assert_eq!(
        (printers[0].host.as_str(), printers[0].port),
        ("192.168.1.10", 19100)
    );
}

#[tokio::test]
async fn pairs_through_the_link_and_adds_printers() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let fake = FakePeer::start();
    let connection = t.agent.connect_peer(fake.link()).await.unwrap();
    assert!(is_peer_id(&connection.peer), "{}", connection.peer);
    assert_eq!(connection.address, format!("127.0.0.1:{}", fake.port));
    let offered: Vec<_> = connection
        .printers
        .iter()
        .map(|p| (p.id.as_str(), p.name.as_str(), p.added))
        .collect();
    assert_eq!(
        offered,
        [(LABEL, "Label", false), (OFFICE, "Office", false)]
    );
    assert_eq!(connection.printers[0].status.state, PrinterState::Ready);

    let pair = &fake.seen("POST", "/api/v1/pair")[0];
    assert_eq!(pair.body["code"], CODE);
    assert_eq!(
        pair.body.get("deviceName").and_then(Value::as_str),
        host_name().as_deref()
    );
    assert_eq!(pair.authorization, None);
    assert_eq!(pair.host, Some(format!("127.0.0.1:{}", fake.port)));
    let listing = &fake.seen("GET", "/api/v1/printers")[0];
    assert_eq!(listing.authorization, Some(format!("Bearer {TOKEN}")));

    let added = t
        .agent
        .add_peer_printers(connection.peer.clone(), vec![LABEL.to_owned()])
        .await
        .unwrap();
    assert_eq!(added.len(), 1);
    let label = &added[0];
    assert_eq!(label.kind, PrinterKind::Network);
    assert_eq!(label.protocol, Some(NetworkProtocol::Agent));
    assert_eq!(label.name, "Label");
    assert_eq!(label.address, Some(format!("127.0.0.1:{}", fake.port)));
    assert_eq!(label.status.state, PrinterState::Ready);
    assert_eq!(label.profile, PrinterProfile::default());
    assert_eq!(
        t.agent.capabilities(&label.id).unwrap(),
        remote_capabilities()
    );

    let again = t
        .agent
        .peer_printers(connection.peer.clone())
        .await
        .unwrap();
    let added_flags: Vec<_> = again.printers.iter().map(|p| p.added).collect();
    assert_eq!(added_flags, [true, false]);

    // Already added printers come back as they are; duplicates count once.
    let both = t
        .agent
        .add_peer_printers(
            connection.peer.clone(),
            vec![LABEL.to_owned(), OFFICE.to_owned(), LABEL.to_owned()],
        )
        .await
        .unwrap();
    assert_eq!(both.len(), 2);
    assert_eq!(both[0].id, label.id);
    assert_eq!(lock(&t.agent.inner().config).network_printers.len(), 2);

    let err = |result: Result<Vec<Printer>, AgentError>| result.unwrap_err().code;
    assert_eq!(
        err(t
            .agent
            .add_peer_printers(connection.peer.clone(), vec!["net-cccccccccccc".to_owned()])
            .await),
        ErrorCode::PrinterNotFound
    );
    assert_eq!(
        err(t
            .agent
            .add_peer_printers(connection.peer.clone(), Vec::new())
            .await),
        ErrorCode::BadRequest
    );
    assert_eq!(
        err(t
            .agent
            .add_peer_printers("peer-0123456789abcdef".to_owned(), vec![LABEL.to_owned()])
            .await),
        ErrorCode::NotFound
    );

    // Connecting again renews the token of the same peer.
    let renewed = t.agent.connect_peer(fake.link()).await.unwrap();
    assert_eq!(renewed.peer, connection.peer);
    assert_eq!(lock(&t.agent.inner().config).peers.len(), 1);

    let wrong_code = format!("http://127.0.0.1:{}/m/#pair={}", fake.port, "x".repeat(22));
    assert_eq!(
        t.agent.connect_peer(wrong_code).await.unwrap_err().code,
        ErrorCode::PairingCodeInvalid
    );
    assert_eq!(
        t.agent
            .connect_peer(format!("http://127.0.0.1:{}/m/#pair={CODE}", closed_port()))
            .await
            .unwrap_err()
            .code,
        ErrorCode::ConnectFailed
    );
    assert_eq!(
        t.agent
            .add_network_printer(NewNetworkPrinter {
                name: "x".to_owned(),
                host: "127.0.0.1".to_owned(),
                port: None,
                protocol: Some(NetworkProtocol::Agent),
                path: None,
                profile: None,
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidPrinterConfig
    );
}

#[tokio::test]
async fn forwards_every_content_type_unchanged() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let fake = FakePeer::start();
    let (_, printers) = add(&t, &fake, &[LABEL]).await;
    let printer = &printers[0].id;
    let options: PrintOptions =
        serde_json::from_value(json!({"paper": "media", "pages": "1"})).unwrap();
    let contents = [
        (json!({"type": "raw", "data": "U0laRSA2MCBtbQ=="}), false),
        (json!({"type": "text", "text": "中文 \"quoted\"\n"}), false),
        (
            json!({"type": "label", "label": {"widthMm": 60, "heightMm": 40, "title": "SF123", "lines": ["收件人"]}}),
            false,
        ),
        // Not decoded here: the other agent validates it.
        (json!({"type": "pdf", "data": "JVBERi0xLjQK"}), true),
        (json!({"type": "image", "data": "iVBORw0KGgo="}), true),
        (json!({"type": "html", "html": "<p>你好</p>"}), true),
        (
            json!({"type": "template", "template": {"version": 1, "page": {"widthMm": 60, "heightMm": 40}, "elements": []}, "data": [{"a": 1}]}),
            true,
        ),
    ];
    for (index, (content, document)) in contents.into_iter().enumerate() {
        let mut request = job(printer, content);
        request.copies = Some(2);
        request.idempotency_key = Some(format!("order-{index}"));
        request.document_name = Some("Waybill SF123".to_owned());
        request.options = document.then(|| options.clone());
        let record = t.agent.submit(request.clone(), Source::Local).unwrap();
        let done = wait_state(&t, &record.id, JobState::Printed).await;
        assert!(!done.tracking);
        assert_eq!(done.system_job_id, None);
        assert_eq!(done.output, None);

        let sent = fake.seen("POST", "/api/v1/jobs").pop().unwrap();
        assert_eq!(sent.authorization, Some(format!("Bearer {TOKEN}")));
        let body = &sent.body;
        assert_eq!(body["printer"], LABEL);
        // The local job id, so a repeated POST cannot print twice.
        assert_eq!(body["idempotencyKey"], record.id.as_str());
        assert_eq!(body["copies"], 2);
        assert_eq!(body["documentName"], "Waybill SF123");
        assert_eq!(
            serde_json::from_value::<JobContent>(body["content"].clone()).unwrap(),
            request.content,
            "{index}"
        );
        let forwarded_options = body
            .get("options")
            .map(|o| serde_json::from_value::<PrintOptions>(o.clone()).unwrap());
        assert_eq!(forwarded_options, request.options, "{index}");
        assert!(body.get("wait").is_none() && body.get("maxPages").is_none());
    }
}

#[tokio::test]
async fn remote_outcomes_map_to_local_states() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let fake = FakePeer::start();
    let (_, printers) = add(&t, &fake, &[LABEL]).await;
    let printer = &printers[0].id;
    let cases = [
        (
            json!({"state": "failed", "error": {"code": "printer_offline", "message": "the printer is offline"}}),
            JobState::Failed,
            Some((ErrorCode::PrinterOffline, "the printer is offline")),
        ),
        (
            json!({"state": "failed", "error": {"code": "code_from_the_future", "message": "new"}}),
            JobState::Failed,
            Some((ErrorCode::PrinterError, "new")),
        ),
        (
            json!({"state": "canceled"}),
            JobState::Failed,
            Some((
                ErrorCode::JobCanceled,
                "the job ended on the other computer without printing",
            )),
        ),
        (
            json!({"state": "expired", "error": {"code": "wait_timeout", "message": "expired"}}),
            JobState::Failed,
            Some((ErrorCode::WaitTimeout, "expired")),
        ),
        // RAW printers over there cannot tell more.
        (
            json!({"state": "submitted", "tracking": false}),
            JobState::Submitted,
            None,
        ),
        (json!({"state": "printed"}), JobState::Printed, None),
    ];
    for (remote, state, error) in cases {
        fake.with(|s| s.job_states = VecDeque::from([remote.clone()]));
        let record = t.agent.submit(raw(printer), Source::Local).unwrap();
        let done = settled(&t, &record.id).await;
        assert_eq!(done.state, state, "{remote}");
        assert!(!done.tracking);
        assert_eq!(
            done.error.as_ref().map(|e| (e.code, e.message.as_str())),
            error,
            "{remote}"
        );
    }

    // A peer that lost the record (restarted): the outcome is unknown.
    fake.with(|s| s.forget_jobs = true);
    let record = t.agent.submit(raw(printer), Source::Local).unwrap();
    let done = settled(&t, &record.id).await;
    assert_eq!(done.state, JobState::Submitted);
    assert_eq!(done.error, None);
}

#[tokio::test]
async fn follows_the_remote_job_until_it_prints() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let fake = FakePeer::start();
    let (_, printers) = add(&t, &fake, &[LABEL]).await;
    fake.with(|s| {
        s.job_states = VecDeque::from([json!({"state": "queued"}), json!({"state": "printed"})]);
    });
    let record = t.agent.submit(raw(&printers[0].id), Source::Local).unwrap();
    let inner = t.agent.inner();
    eventually("the job to be queued on the other computer", || {
        inner.job(&record.id).is_some_and(|r| {
            r.state == JobState::Submitted
                && r.tracking
                && r.spooler == Some(vec![SpoolerJobStatus::Queued])
        })
    })
    .await;
    let done = wait_state(&t, &record.id, JobState::Printed).await;
    assert_eq!(done.spooler, None);
    assert_eq!(fake.seen("POST", "/api/v1/jobs").len(), 1);
}

#[tokio::test]
async fn refused_jobs_fail_with_the_peer_error() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let fake = FakePeer::start();
    let (_, printers) = add(&t, &fake, &[LABEL]).await;
    let printer = &printers[0].id;
    fake.with(|s| {
        s.refuse_jobs = Some((
            400,
            error_json("invalid_base64", "content.data is not base64"),
        ));
    });
    let record = t.agent.submit(raw(printer), Source::Local).unwrap();
    let failed = wait_state(&t, &record.id, JobState::Failed).await;
    let error = failed.error.unwrap();
    assert_eq!(error.code, ErrorCode::InvalidBase64);
    assert_eq!(error.message, "content.data is not base64");

    fake.with(|s| s.refuse_jobs = Some((502, json!("<html>bad gateway</html>"))));
    let record = t.agent.submit(raw(printer), Source::Local).unwrap();
    let failed = wait_state(&t, &record.id, JobState::Failed).await;
    assert_eq!(failed.error.unwrap().code, ErrorCode::PrinterError);
}

#[tokio::test]
async fn a_lost_answer_is_sent_again_with_the_same_key() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let fake = FakePeer::start();
    let (_, printers) = add(&t, &fake, &[LABEL]).await;
    fake.with(|s| s.lose_next_answer = true);
    let record = t.agent.submit(raw(&printers[0].id), Source::Local).unwrap();
    wait_state(&t, &record.id, JobState::Printed).await;
    let posts = fake.seen("POST", "/api/v1/jobs");
    assert_eq!(posts.len(), 2);
    for post in &posts {
        assert_eq!(post.body["idempotencyKey"], record.id.as_str());
    }
    // One job over there.
    assert_eq!(fake.with(|s| s.jobs.len()), 1);
}

#[tokio::test]
async fn a_revoked_computer_is_peer_unauthorized() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let fake = FakePeer::start();
    let (peer, printers) = add(&t, &fake, &[LABEL]).await;
    let printer = &printers[0].id;
    fake.with(|s| s.unauthorized = true);

    let record = t.agent.submit(raw(printer), Source::Local).unwrap();
    let failed = wait_state(&t, &record.id, JobState::Failed).await;
    assert_eq!(failed.error.unwrap().code, ErrorCode::PeerUnauthorized);
    assert_eq!(
        t.agent.peer_printers(peer).await.unwrap_err().code,
        ErrorCode::PeerUnauthorized
    );
    t.agent.inner().refresh_network().await;
    let status = t
        .agent
        .printers()
        .into_iter()
        .find(|p| &p.id == printer)
        .unwrap()
        .status;
    assert_eq!(status.state, PrinterState::Error);
}

#[tokio::test]
async fn an_unreachable_peer_fails_jobs_and_shows_offline() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let fake = FakePeer::start();
    let (_, printers) = add(&t, &fake, &[LABEL]).await;
    let printer = &printers[0].id;
    let port = closed_port();
    t.agent
        .inner()
        .update_config(|config| {
            config.peers[0].port = port;
            config.network_printers[0].port = port;
            Ok(())
        })
        .unwrap();

    let record = t.agent.submit(raw(printer), Source::Local).unwrap();
    let failed = wait_state(&t, &record.id, JobState::Failed).await;
    let error = failed.error.unwrap();
    assert_eq!(error.code, ErrorCode::ConnectFailed);
    assert!(!error.message.contains("127.0.0.1"), "{}", error.message);
    t.agent.inner().refresh_network().await;
    let status = t
        .agent
        .printers()
        .into_iter()
        .find(|p| &p.id == printer)
        .unwrap()
        .status;
    assert_eq!(status.state, PrinterState::Offline);
    assert_eq!(status.details, vec![StatusDetail::Unreachable]);
}

#[tokio::test]
async fn a_printer_the_peer_dropped_is_in_error() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let fake = FakePeer::start();
    let (_, printers) = add(&t, &fake, &[OFFICE]).await;
    fake.with(|s| s.printers.retain(|p| p["id"] != OFFICE));
    t.agent.inner().refresh_network().await;
    let status = t
        .agent
        .printers()
        .into_iter()
        .find(|p| p.id == printers[0].id)
        .unwrap()
        .status;
    assert_eq!(status.state, PrinterState::Error);
    assert_eq!(status.details, vec![StatusDetail::NotAvailable]);
}

#[tokio::test]
async fn previews_come_from_the_peer() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let fake = FakePeer::start();
    let (_, printers) = add(&t, &fake, &[LABEL]).await;
    let mut request = job(
        &printers[0].id,
        json!({"type": "pdf", "data": "JVBERi0xLjQK"}),
    );
    request.copies = Some(3);
    let preview = t
        .agent
        .preview(request.clone(), Source::Local, Some(5))
        .await
        .unwrap();
    assert_eq!(preview, remote_preview());
    let sent = &fake.seen("POST", "/api/v1/preview")[0];
    assert_eq!(sent.body["printer"], LABEL);
    assert_eq!(sent.body["maxPages"], 5);
    assert_eq!(sent.body["copies"], 3);
    assert!(sent.body.get("idempotencyKey").is_none());
    assert_eq!(
        serde_json::from_value::<JobContent>(sent.body["content"].clone()).unwrap(),
        request.content
    );
    // Content without pages is refused here, as for any printer.
    let err = t
        .agent
        .preview(raw(&printers[0].id), Source::Local, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PreviewUnavailable);
    assert_eq!(fake.seen("POST", "/api/v1/preview").len(), 1);
}

#[tokio::test]
async fn removing_the_last_printer_forgets_the_peer() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let fake = FakePeer::start();
    let (peer, printers) = add(&t, &fake, &[LABEL, OFFICE]).await;
    t.agent.remove_printer(&printers[0].id).unwrap();
    assert_eq!(lock(&t.agent.inner().config).peers.len(), 1);
    t.agent.remove_printer(&printers[1].id).unwrap();
    assert!(lock(&t.agent.inner().config).peers.is_empty());
    assert_eq!(
        t.agent.peer_printers(peer).await.unwrap_err().code,
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn agent_printers_are_renamed_and_moved_but_not_profiled() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let fake = FakePeer::start();
    let (peer, printers) = add(&t, &fake, &[LABEL, OFFICE]).await;
    let id = &printers[0].id;
    let update = |u: PrinterUpdate| t.agent.update_printer(id, u);

    let err = update(PrinterUpdate {
        profile: Some(PrinterProfile::default()),
        ..PrinterUpdate::default()
    })
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::BadRequest);
    for protocol in [NetworkProtocol::Raw, NetworkProtocol::Ipp] {
        let err = update(PrinterUpdate {
            protocol: Some(protocol),
            ..PrinterUpdate::default()
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
    }
    let renamed = update(PrinterUpdate {
        name: Some(" Front desk ".to_owned()),
        ..PrinterUpdate::default()
    })
    .unwrap();
    assert_eq!(renamed.name, "Front desk");

    // Another agent that does not know this computer: nothing moves.
    let stranger = FakePeer::start();
    stranger.with(|s| s.unauthorized = true);
    let err = update(PrinterUpdate {
        port: Some(stranger.port),
        ..PrinterUpdate::default()
    })
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::PeerUnauthorized);
    assert_eq!(t.agent.inner().peer(&peer).unwrap().port, fake.port);

    // The same agent at a new address: every printer of the peer follows.
    let moved_to = FakePeer::start();
    let moved = update(PrinterUpdate {
        port: Some(moved_to.port),
        ..PrinterUpdate::default()
    })
    .unwrap();
    let address = format!("127.0.0.1:{}", moved_to.port);
    assert_eq!(moved.address.as_deref(), Some(address.as_str()));
    let other = t
        .agent
        .printers()
        .into_iter()
        .find(|p| p.id == printers[1].id)
        .unwrap();
    assert_eq!(other.address.as_deref(), Some(address.as_str()));
    assert_eq!(t.agent.inner().peer(&peer).unwrap().port, moved_to.port);

    let record = t.agent.submit(raw(id), Source::Local).unwrap();
    wait_state(&t, &record.id, JobState::Printed).await;
    assert_eq!(moved_to.seen("POST", "/api/v1/jobs").len(), 1);
}

#[tokio::test]
async fn forwards_to_another_agent() {
    let remote = TestAgent::start(FakeSystem::new(&[("Label", PrinterState::Ready)])).await;
    let crate::ServiceStatus::Running { port, .. } = remote.agent.service() else {
        panic!("the other agent is not listening");
    };
    let (code, _) = remote.agent.inner().issue_pairing_code().unwrap();
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let connection = t
        .agent
        .connect_peer(format!("http://127.0.0.1:{port}/m/#pair={code}"))
        .await
        .unwrap();
    let remote_id = ids::system_printer_id("Label");
    assert_eq!(connection.printers.len(), 1);
    assert_eq!(connection.printers[0].id, remote_id);
    let devices = remote.agent.devices();
    assert_eq!(devices.len(), 1);
    assert_eq!(
        devices[0].name,
        host_name().unwrap_or_else(|| "Device".to_owned())
    );

    let printers = t
        .agent
        .add_peer_printers(connection.peer, vec![remote_id.clone()])
        .await
        .unwrap();
    let mut request = raw(&printers[0].id);
    request.document_name = Some("Waybill".to_owned());
    let record = t.agent.submit(request, Source::Local).unwrap();
    wait_state(&t, &record.id, JobState::Printed).await;
    let sent = remote.fake.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].data, b"SIZE 60 mm");
    assert_eq!(sent[0].document, "Waybill");
    let forwarded = &remote.agent.jobs()[0];
    assert_eq!(forwarded.printer, remote_id);
    assert!(
        matches!(&forwarded.source, Source::Device { device_id, .. } if device_id == &devices[0].id)
    );

    remote.agent.revoke_device(&devices[0].id).unwrap();
    let record = t.agent.submit(raw(&printers[0].id), Source::Local).unwrap();
    let failed = wait_state(&t, &record.id, JobState::Failed).await;
    assert_eq!(failed.error.unwrap().code, ErrorCode::PeerUnauthorized);
    assert_eq!(remote.fake.sent().len(), 1);
}

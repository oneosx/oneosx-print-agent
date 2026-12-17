//! The agent side against an in-test fake relay (a WebSocket server) and a
//! client implemented with the same primitives as the protocol prescribes.

use futures_util::{SinkExt as _, StreamExt as _};
use ring::aead::NONCE_LEN;
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

use super::crypto::{self, AgentKey};
use super::*;
use crate::agent::lock;
use crate::model::PrinterState;
use crate::testing::{FakeSystem, TestAgent, eventually, within};

const PRINTER: &str = "Gprinter GP-1134T";

/// Accepts agent connections; hands each to the test with the request's
/// path and `Authorization` header.
struct FakeRelay {
    base: String,
    connections: mpsc::UnboundedReceiver<Connection>,
}

struct Connection {
    path: String,
    authorization: Option<String>,
    socket: WebSocketStream<TcpStream>,
}

impl FakeRelay {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (sender, connections) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let mut seen = None;
                let socket = tokio_tungstenite::accept_hdr_async(
                    tcp,
                    |request: &Request, response: Response| {
                        seen = Some((
                            request.uri().path().to_owned(),
                            request
                                .headers()
                                .get("authorization")
                                .map(|value| value.to_str().unwrap().to_owned()),
                        ));
                        Ok(response)
                    },
                )
                .await;
                let (Ok(socket), Some((path, authorization))) = (socket, seen) else {
                    continue;
                };
                let _ = sender.send(Connection {
                    path,
                    authorization,
                    socket,
                });
            }
        });
        Self { base, connections }
    }

    async fn accept(&mut self) -> Connection {
        within(self.connections.recv()).await.unwrap()
    }
}

impl Connection {
    /// Forwards a client envelope and returns the agent's answer.
    async fn call(&mut self, id: &str, envelope: &Value) -> Value {
        let frame = json!({ "type": "request", "id": id, "envelope": envelope });
        self.socket
            .send(Message::text(frame.to_string()))
            .await
            .unwrap();
        loop {
            let message = within(self.socket.next()).await.unwrap().unwrap();
            if let Message::Text(text) = message {
                let frame: Value = serde_json::from_str(text.as_str()).unwrap();
                assert_eq!(frame["type"], "response");
                if frame["id"] == id {
                    return frame["envelope"].clone();
                }
            }
        }
    }
}

/// What a client keeps after pairing.
struct Credentials {
    agent: String,
    device: String,
    token: String,
    key: [u8; 32],
}

fn now() -> f64 {
    now_millis() as f64
}

fn open(key: &[u8; 32], aad: &str, envelope: &Value) -> Value {
    assert_eq!(envelope["v"], 1, "{envelope}");
    let nonce = crypto::from_b64u_array::<NONCE_LEN>(envelope["nonce"].as_str().unwrap()).unwrap();
    let data = crypto::from_b64u(envelope["data"].as_str().unwrap()).unwrap();
    serde_json::from_slice(&crypto::open(key, &nonce, aad, data).unwrap()).unwrap()
}

fn seal(key: &[u8; 32], aad: &str, plaintext: &Value) -> (String, String) {
    let nonce = crypto::nonce().unwrap();
    let data = crypto::seal(key, &nonce, aad, plaintext.to_string().as_bytes()).unwrap();
    (crypto::b64u(&nonce), crypto::b64u(&data))
}

fn plain_code(envelope: &Value) -> &str {
    assert_eq!(envelope["v"], 1, "{envelope}");
    envelope["error"]["code"].as_str().unwrap_or_default()
}

/// The fragment parameters of a pairing link.
fn link_params(link: &str) -> (String, String, String) {
    let (_, fragment) = link.split_once("#").unwrap();
    let mut params = fragment
        .split('&')
        .map(|pair| pair.split_once('=').unwrap());
    let (k1, agent) = params.next().unwrap();
    let (k2, code) = params.next().unwrap();
    let (k3, key) = params.next().unwrap();
    assert_eq!((k1, k2, k3), ("relay", "code", "key"));
    (agent.to_owned(), code.to_owned(), key.to_owned())
}

/// A pair envelope for `link` and the key to open its reply.
fn pair_envelope(link: &str, name: &str, ts: f64) -> (Value, [u8; 32], String, String) {
    let (agent, code, agent_pub) = link_params(link);
    let pairing = crypto::pairing_id(&code);
    let client = AgentKey::generate().unwrap();
    let client_pub = crypto::b64u(client.public());
    let shared = client
        .agree(&crypto::from_b64u(&agent_pub).unwrap())
        .unwrap();
    let key = crypto::pair_key(&shared, &code).unwrap();
    let (nonce, data) = seal(
        &key,
        &crypto::pair_aad(&agent, &pairing),
        &json!({ "deviceName": name, "ts": ts }),
    );
    let envelope = json!({
        "v": 1, "type": "pair", "pairing": pairing, "key": client_pub, "nonce": nonce, "data": data,
    });
    (envelope, key, agent, pairing)
}

async fn pair(t: &TestAgent, relay: &mut Connection, name: &str) -> Credentials {
    let pairing = t.agent.create_relay_pairing().unwrap();
    let (envelope, key, agent, pairing_id) = pair_envelope(&pairing.link, name, now());
    let reply = relay.call("pair-1", &envelope).await;
    let reply = open(&key, &crypto::pair_reply_aad(&agent, &pairing_id), &reply);
    Credentials {
        agent,
        device: reply["deviceId"].as_str().unwrap().to_owned(),
        token: reply["token"].as_str().unwrap().to_owned(),
        key: crypto::from_b64u_array(reply["key"].as_str().unwrap()).unwrap(),
    }
}

/// A request envelope with explicit id and timestamp.
fn request(
    credentials: &Credentials,
    id: &str,
    ts: f64,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Value {
    let mut plaintext = json!({
        "id": id, "ts": ts, "method": method, "path": path, "token": credentials.token,
    });
    if let Some(body) = body {
        plaintext["body"] = body;
    }
    let (nonce, data) = seal(
        &credentials.key,
        &crypto::request_aad(&credentials.agent, &credentials.device),
        &plaintext,
    );
    json!({ "v": 1, "type": "request", "device": credentials.device, "nonce": nonce, "data": data })
}

/// Opens an encrypted response; returns status and body.
fn response(credentials: &Credentials, id: &str, envelope: &Value) -> (u16, Value) {
    let reply = open(
        &credentials.key,
        &crypto::response_aad(&credentials.agent, &credentials.device, id),
        envelope,
    );
    assert_eq!(reply["id"], id);
    (
        u16::try_from(reply["status"].as_u64().unwrap()).unwrap(),
        reply["body"].clone(),
    )
}

async fn connected(t: &TestAgent) -> String {
    eventually("relay connection", || {
        matches!(t.agent.relay().status, RelayStatus::Connected { .. })
    })
    .await;
    match t.agent.relay().status {
        RelayStatus::Connected { agent_id } => agent_id,
        other => panic!("{other:?}"),
    }
}

async fn agent_with_relay() -> (TestAgent, FakeRelay, Connection) {
    let t = TestAgent::start(FakeSystem::new(&[(PRINTER, PrinterState::Ready)])).await;
    let mut relay = FakeRelay::start().await;
    let info = t
        .agent
        .set_relay(Some(format!("{}/", relay.base)), true)
        .unwrap();
    assert_eq!(info.url.as_deref(), Some(relay.base.as_str()));
    assert!(info.enabled);
    let connection = relay.accept().await;
    (t, relay, connection)
}

#[test]
fn urls_are_validated_and_normalized() {
    for (raw, normalized) in [
        ("https://Relay.Example.com", "https://relay.example.com"),
        (
            "HTTPS://relay.example.com:443/",
            "https://relay.example.com",
        ),
        (
            "https://relay.example.com:8443/print/",
            "https://relay.example.com:8443/print",
        ),
        (
            "https://relay.example.com/A/b",
            "https://relay.example.com/A/b",
        ),
        ("http://127.0.0.1:8080", "http://127.0.0.1:8080"),
        ("http://localhost", "http://localhost"),
        ("http://[::1]:8080/", "http://[::1]:8080"),
        ("https://[2001:DB8::1]", "https://[2001:db8::1]"),
        (" https://relay.example.com ", "https://relay.example.com"),
    ] {
        assert_eq!(normalize_url(raw).unwrap(), normalized, "{raw}");
    }
    for bad in [
        "",
        "relay.example.com",
        "ftp://relay.example.com",
        "http://relay.example.com",
        "http://192.168.1.2",
        "https://",
        "https://relay.example.com?x=1",
        "https://relay.example.com/#x",
        "https://user@relay.example.com",
        "https://relay.example.com:0",
        "https://relay.example.com:99999",
        "https://relay.example.com:",
        "https://relay example.com",
        "https://relay.example.com/a b",
        "https://[::1",
    ] {
        assert_eq!(
            normalize_url(bad).unwrap_err().code,
            ErrorCode::BadRequest,
            "{bad}"
        );
    }
    let url = RelayUrl::parse("https://relay.example.com:8443/x").unwrap();
    assert_eq!(
        url.agent_endpoint(),
        "wss://relay.example.com:8443/x/v1/agent"
    );
    let url = RelayUrl::parse("http://[::1]").unwrap();
    assert_eq!(url.host, "::1");
    assert_eq!(url.agent_endpoint(), "ws://[::1]/v1/agent");
}

#[test]
fn types_serialize_like_the_contract() {
    let info = RelayInfo {
        url: Some("https://relay.example.com".to_owned()),
        enabled: true,
        status: RelayStatus::Connected {
            agent_id: "mIUHMdpD1aeqtGJ7kxHMgA".to_owned(),
        },
    };
    assert_eq!(
        serde_json::to_value(&info).unwrap(),
        json!({
            "url": "https://relay.example.com",
            "enabled": true,
            "status": { "state": "connected", "agentId": "mIUHMdpD1aeqtGJ7kxHMgA" },
        })
    );
    assert_eq!(
        serde_json::to_value(RelayStatus::Off).unwrap(),
        json!({ "state": "off" })
    );
    let failed = RelayStatus::Failed {
        error: AgentError::new(ErrorCode::ConnectFailed, "x"),
    };
    assert_eq!(
        serde_json::to_value(failed).unwrap(),
        json!({ "state": "failed", "error": { "code": "connect_failed", "message": "x" } })
    );
}

#[test]
fn sanitize_drops_broken_entries_only() {
    let mut relay = RelayConfig {
        url: Some("https://Relay.example.com/".to_owned()),
        enabled: true,
        secret: Some("short".to_owned()),
    };
    let key = crypto::b64u(&[7; 32]);
    let mut devices = vec![
        StoredDevice {
            id: "dev_1".to_owned(),
            name: "a".to_owned(),
            paired_at: String::new(),
            token_sha256: String::new(),
            relay_key: Some(key.clone()),
        },
        StoredDevice {
            id: "dev_2".to_owned(),
            name: "b".to_owned(),
            paired_at: String::new(),
            token_sha256: String::new(),
            relay_key: Some("AAAA".to_owned()),
        },
    ];
    sanitize(&mut relay, &mut devices);
    assert_eq!(relay.url, None);
    assert_eq!(relay.secret, None);
    assert!(relay.enabled);
    assert_eq!(devices[0].relay_key.as_deref(), Some(key.as_str()));
    assert_eq!(devices[1].relay_key, None);
    // The secret never shows in debug output.
    let relay = RelayConfig {
        secret: Some(crypto::b64u(&[1; 32])),
        ..RelayConfig::default()
    };
    assert!(!format!("{relay:?}").contains(&crypto::b64u(&[1; 32])));
}

#[tokio::test]
async fn settings_without_a_connection() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    assert_eq!(
        t.agent.relay(),
        RelayInfo {
            url: None,
            enabled: false,
            status: RelayStatus::Off,
        }
    );
    assert_eq!(
        t.agent.create_relay_pairing().unwrap_err().code,
        ErrorCode::RelayNotConfigured
    );
    assert_eq!(
        t.agent
            .set_relay(Some("http://relay.example.com".to_owned()), true)
            .unwrap_err()
            .code,
        ErrorCode::BadRequest
    );
    // Disabled: stored, identity created, no connection.
    let mut events = t.agent.subscribe();
    let info = t
        .agent
        .set_relay(Some("https://relay.example.com".to_owned()), false)
        .unwrap();
    assert_eq!(info.status, RelayStatus::Off);
    assert_eq!(
        events.try_recv().unwrap(),
        crate::events::Event::Relay {
            relay: info.clone()
        }
    );
    let secret = lock(&t.agent.inner().config).relay.secret.clone().unwrap();
    assert_eq!(crypto::from_b64u(&secret).unwrap().len(), 32);
    // Changing the URL keeps the identity; clearing it too.
    t.agent
        .set_relay(Some("https://other.example.com".to_owned()), false)
        .unwrap();
    t.agent.set_relay(None, false).unwrap();
    let config = lock(&t.agent.inner().config).relay.clone();
    assert_eq!(config.secret.as_deref(), Some(secret.as_str()));
    assert_eq!(config.url, None);
    let saved = std::fs::read_to_string(t.dir.path().join("config.json")).unwrap();
    assert!(saved.contains(&secret), "{saved}");
}

#[tokio::test]
async fn pairs_and_serves_requests_over_the_relay() {
    let (t, _relay, mut relay) = agent_with_relay().await;
    let agent_id = connected(&t).await;
    // The agent authenticates with its secret, whose hash is its id.
    assert_eq!(relay.path, "/v1/agent");
    let secret = lock(&t.agent.inner().config).relay.secret.clone().unwrap();
    assert_eq!(relay.authorization, Some(format!("Bearer {secret}")));
    assert_eq!(
        agent_id,
        crypto::agent_id(&crypto::from_b64u(&secret).unwrap())
    );

    let pairing = t.agent.create_relay_pairing().unwrap();
    assert!(
        pairing.link.starts_with(&format!(
            "{}/m/#relay={agent_id}&code=",
            t.agent.relay().url.unwrap()
        )),
        "{}",
        pairing.link
    );
    assert!(pairing.qr_svg.contains("<svg"));
    let (envelope, key, agent, pairing_id) = pair_envelope(&pairing.link, "Phone", now());
    let reply = relay.call("p1", &envelope).await;
    let reply = open(&key, &crypto::pair_reply_aad(&agent, &pairing_id), &reply);
    let device = reply["deviceId"].as_str().unwrap().to_owned();
    let devices = t.agent.devices();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].id, device);
    assert_eq!(devices[0].name, "Phone");
    assert!(devices[0].relay);
    assert_eq!(serde_json::to_value(&devices[0]).unwrap()["relay"], true);
    let stored = lock(&t.agent.inner().config).devices[0].relay_key.clone();
    assert_eq!(stored.as_deref(), reply["key"].as_str());
    // Single use.
    let again = relay.call("p2", &envelope).await;
    assert_eq!(plain_code(&again), "pairing_code_invalid");

    let credentials = Credentials {
        agent,
        device,
        token: reply["token"].as_str().unwrap().to_owned(),
        key: crypto::from_b64u_array(reply["key"].as_str().unwrap()).unwrap(),
    };
    // A job goes through the shared dispatcher into the queue.
    let job = json!({"content": {"type": "raw", "data": "SEVMTE8="}});
    let envelope = request(&credentials, "r1", now(), "POST", "/api/v1/jobs", Some(job));
    let answer = relay.call("q1", &envelope).await;
    let (status, body) = response(&credentials, "r1", &answer);
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["source"]["kind"], "device");
    eventually("the job to reach the printer", || {
        t.fake.sent().iter().any(|sent| sent.data == b"HELLO")
    })
    .await;

    // Replays and stale requests are refused, encrypted.
    let answer = relay.call("q2", &envelope).await;
    let (status, body) = response(&credentials, "r1", &answer);
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "request_expired");
    let stale = now() - 6.0 * 60_000.0;
    let envelope = request(&credentials, "r2", stale, "GET", "/api/v1/printers", None);
    let (status, body) = response(&credentials, "r2", &relay.call("q3", &envelope).await);
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "request_expired");

    // Endpoints outside the relay set, and `wait`.
    let envelope = request(
        &credentials,
        "r3",
        now(),
        "POST",
        "/api/v1/pair",
        Some(json!({})),
    );
    let (status, _) = response(&credentials, "r3", &relay.call("q4", &envelope).await);
    assert_eq!(status, 404);
    let envelope = request(&credentials, "r4", now(), "GET", "/api/v1/printers", None);
    let (status, body) = response(&credentials, "r4", &relay.call("q5", &envelope).await);
    assert_eq!(status, 200);
    assert_eq!(body["printers"][0]["name"], PRINTER);

    // Unknown devices and foreign keys are unauthorized, in plain text.
    let stranger = Credentials {
        key: [9; 32],
        token: String::new(),
        agent: credentials.agent.clone(),
        device: "dev_0000000000000000".to_owned(),
    };
    let envelope = request(&stranger, "r5", now(), "GET", "/api/v1/health", None);
    assert_eq!(
        plain_code(&relay.call("q6", &envelope).await),
        "unauthorized"
    );
    let forged = Credentials {
        key: [9; 32],
        token: credentials.token.clone(),
        agent: credentials.agent.clone(),
        device: credentials.device.clone(),
    };
    let envelope = request(&forged, "r6", now(), "GET", "/api/v1/health", None);
    assert_eq!(
        plain_code(&relay.call("q7", &envelope).await),
        "unauthorized"
    );
    // Malformed envelopes.
    let answer = relay.call("q8", &json!({ "v": 1, "type": "other" })).await;
    assert_eq!(plain_code(&answer), "bad_request");

    // A revoked device loses its key with it.
    t.agent.revoke_device(&credentials.device).unwrap();
    assert!(lock(&t.agent.inner().config).devices.is_empty());
    let envelope = request(&credentials, "r7", now(), "GET", "/api/v1/health", None);
    assert_eq!(
        plain_code(&relay.call("q9", &envelope).await),
        "unauthorized"
    );
}

#[tokio::test]
async fn stale_pairings_and_disabling_end_pairing() {
    let (t, _relay, mut relay) = agent_with_relay().await;
    connected(&t).await;
    let pairing = t.agent.create_relay_pairing().unwrap();
    let (envelope, ..) = pair_envelope(&pairing.link, "Old", now() - 6.0 * 60_000.0);
    assert_eq!(
        plain_code(&relay.call("p1", &envelope).await),
        "request_expired"
    );
    assert!(t.agent.devices().is_empty());
    // Pairing works once more with a fresh link.
    let credentials = pair(&t, &mut relay, "Fresh").await;
    assert_eq!(t.agent.devices()[0].id, credentials.device);

    // Turning the relay off drops the connection and outstanding links.
    let pairing = t.agent.create_relay_pairing().unwrap();
    let info = t.agent.set_relay(t.agent.relay().url, false).unwrap();
    assert_eq!(info.status, RelayStatus::Off);
    let ended = within(async {
        loop {
            match relay.socket.next().await {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                Some(Ok(_)) => {}
            }
        }
    });
    ended.await;
    let (_, code, _) = link_params(&pairing.link);
    assert!(
        t.agent
            .inner()
            .take_relay_pairing(&crypto::pairing_id(&code))
            .is_none()
    );
    assert_eq!(
        t.agent.create_relay_pairing().unwrap_err().code,
        ErrorCode::RelayNotConfigured
    );
}

#[tokio::test]
async fn reconnects_after_the_relay_drops() {
    let (t, mut fake, relay) = agent_with_relay().await;
    let agent_id = connected(&t).await;
    let mut events = t.agent.subscribe();
    drop(relay);
    let mut relay = fake.accept().await;
    eventually("reconnection", || {
        t.agent.relay().status
            == RelayStatus::Connected {
                agent_id: agent_id.clone(),
            }
    })
    .await;
    let mut seen = Vec::new();
    while let Ok(crate::events::Event::Relay { relay }) = events.try_recv() {
        seen.push(relay.status);
    }
    assert!(
        seen.iter().any(|status| matches!(status, RelayStatus::Failed { error } if error.code == ErrorCode::ConnectFailed)),
        "{seen:?}"
    );
    // The new connection serves requests.
    let credentials = pair(&t, &mut relay, "Phone").await;
    let envelope = request(&credentials, "r1", now(), "GET", "/api/v1/health", None);
    let (status, body) = response(&credentials, "r1", &relay.call("q1", &envelope).await);
    assert_eq!(status, 200);
    assert_eq!(body["name"], "oneosx-print-agent");
}

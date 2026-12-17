use std::net::SocketAddr;

use axum::body::Body;
use axum::http::{Request, header};
use http_body_util::BodyExt as _;
use oneosx_print_agent::model::{Capabilities, UiLanguage};
use oneosx_print_agent::system::{
    Document, DocumentOutcome, DocumentSettings, SpoolerJob, SystemPrinter, SystemPrinters,
};
use oneosx_print_agent::{AgentOptions, SettingsUpdate};
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::*;
use crate::store::PasswordStore;

const PASSWORD: &str = "correct horse";

struct NoPrinters;

fn no_printer() -> AgentError {
    AgentError::new(ErrorCode::PrinterNotFound, "no printers in tests")
}

impl SystemPrinters for NoPrinters {
    fn list(&self) -> Result<Vec<SystemPrinter>, AgentError> {
        Ok(Vec::new())
    }

    fn send_raw(&self, _: &str, _: &str, _: &[u8]) -> Result<Option<u32>, AgentError> {
        Err(no_printer())
    }

    fn capabilities(&self, _: &str) -> Result<Capabilities, AgentError> {
        Err(no_printer())
    }

    fn print_document(
        &self,
        _: &str,
        _: &str,
        _: &Document,
        _: &DocumentSettings,
    ) -> Result<DocumentOutcome, AgentError> {
        Err(no_printer())
    }

    fn job_state(&self, _: &str, _: u32) -> Result<SpoolerJob, AgentError> {
        Err(no_printer())
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    state: AdminState,
    router: Router,
}

async fn harness(secure_cookie: bool) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let agent = Agent::start(AgentOptions {
        data_dir: dir.path().to_path_buf(),
        system: Box::new(NoPrinters),
        assets: None,
        html: None,
        server: None,
        design: false,
    })
    .await
    .unwrap();
    let admin = Admin::load(PasswordStore::new(dir.path()), secure_cookie).unwrap();
    let state = AdminState {
        agent,
        admin: Arc::new(admin),
        logs: LogTail::default(),
    };
    Harness {
        router: router(state.clone()),
        state,
        _dir: dir,
    }
}

/// What a request carries besides method, path and body.
#[derive(Clone, Copy, Default)]
struct With<'a> {
    cookie: Option<&'a str>,
    csrf: bool,
    peer: Option<[u8; 4]>,
}

const ADMIN: With<'static> = With {
    cookie: None,
    csrf: true,
    peer: None,
};

impl<'a> With<'a> {
    fn session(cookie: &'a str) -> Self {
        Self {
            cookie: Some(cookie),
            csrf: true,
            peer: None,
        }
    }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Reply {
    fn code(&self) -> &str {
        self.body["error"]["code"].as_str().unwrap_or("")
    }

    /// `name=value` of the Set-Cookie header.
    fn cookie(&self) -> String {
        let set = self.headers[SET_COOKIE].to_str().unwrap();
        set.split(';').next().unwrap().to_owned()
    }
}

impl Harness {
    async fn send(&self, method: &str, path: &str, body: Option<Value>, with: With<'_>) -> Reply {
        let mut request = Request::builder().method(method).uri(path);
        if let Some(cookie) = with.cookie {
            request = request.header(header::COOKIE, cookie);
        }
        if with.csrf {
            request = request.header("x-oneosx-admin", "1");
        }
        let mut request = match body {
            Some(body) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();
        if let Some(ip) = with.peer {
            request
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from((ip, 50000))));
        }
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        Reply {
            status,
            headers,
            body,
        }
    }

    /// Completes the setup and returns the session cookie.
    async fn set_up(&self) -> String {
        let code = self.state.admin.setup_code().unwrap();
        let reply = self
            .send(
                "POST",
                "/admin/api/setup",
                Some(json!({"code": code, "password": PASSWORD})),
                ADMIN,
            )
            .await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT);
        reply.cookie()
    }

    async fn invoke(&self, command: &str, args: Value, cookie: &str) -> Reply {
        self.send(
            "POST",
            &format!("/admin/api/invoke/{command}"),
            Some(args),
            With::session(cookie),
        )
        .await
    }
}

#[tokio::test]
async fn first_run_setup_needs_the_code_and_signs_in() {
    let h = harness(false).await;
    let session = h
        .send("GET", "/admin/api/session", None, With::default())
        .await;
    assert_eq!(
        session.body,
        json!({"authenticated": false, "setupRequired": true})
    );
    let code = h.state.admin.setup_code().unwrap();

    let no_header = h
        .send(
            "POST",
            "/admin/api/setup",
            Some(json!({"code": code, "password": PASSWORD})),
            With::default(),
        )
        .await;
    assert_eq!(no_header.status, StatusCode::BAD_REQUEST);
    let wrong = h
        .send(
            "POST",
            "/admin/api/setup",
            Some(json!({"code": "12345678x", "password": PASSWORD})),
            ADMIN,
        )
        .await;
    assert_eq!(
        (wrong.status, wrong.code()),
        (StatusCode::FORBIDDEN, "setup_code_invalid")
    );
    let short = h
        .send(
            "POST",
            "/admin/api/setup",
            Some(json!({"code": code, "password": "密码太短了"})),
            ADMIN,
        )
        .await;
    assert_eq!(
        (short.status, short.code()),
        (StatusCode::BAD_REQUEST, "bad_request")
    );
    assert!(h.state.admin.setup_required());

    let done = h
        .send(
            "POST",
            "/admin/api/setup",
            Some(json!({"code": code, "password": PASSWORD})),
            ADMIN,
        )
        .await;
    assert_eq!(done.status, StatusCode::NO_CONTENT);
    let set_cookie = done.headers[SET_COOKIE].to_str().unwrap();
    for attribute in [
        "HttpOnly",
        "SameSite=Strict",
        "Path=/admin",
        "Max-Age=43200",
    ] {
        assert!(set_cookie.contains(attribute), "{set_cookie}");
    }
    assert!(!set_cookie.contains("Secure"), "plain HTTP: {set_cookie}");
    let token = done.cookie().split_once('=').unwrap().1.to_owned();
    assert_eq!(token.len(), 64, "256-bit token in hex");

    let session = h
        .send(
            "GET",
            "/admin/api/session",
            None,
            With::session(&done.cookie()),
        )
        .await;
    assert_eq!(
        session.body,
        json!({"authenticated": true, "setupRequired": false})
    );
    // The code is spent.
    let again = h
        .send(
            "POST",
            "/admin/api/setup",
            Some(json!({"code": code, "password": PASSWORD})),
            ADMIN,
        )
        .await;
    assert_eq!(again.code(), "setup_code_invalid");
}

#[tokio::test]
async fn login_rejects_wrong_passwords_and_limits_attempts_per_address() {
    let h = harness(true).await;
    h.set_up().await;
    let from = |ip: [u8; 4]| With {
        peer: Some(ip),
        ..ADMIN
    };
    let lan = [192, 168, 1, 20];
    for _ in 0..5 {
        let wrong = h
            .send(
                "POST",
                "/admin/api/login",
                Some(json!({"password": "wrong password"})),
                from(lan),
            )
            .await;
        assert_eq!(
            (wrong.status, wrong.code()),
            (StatusCode::UNAUTHORIZED, "admin_auth_failed")
        );
    }
    let limited = h
        .send(
            "POST",
            "/admin/api/login",
            Some(json!({"password": PASSWORD})),
            from(lan),
        )
        .await;
    assert_eq!(
        (limited.status, limited.code()),
        (StatusCode::TOO_MANY_REQUESTS, "rate_limited")
    );

    let ok = h
        .send(
            "POST",
            "/admin/api/login",
            Some(json!({"password": PASSWORD})),
            from([192, 168, 1, 21]),
        )
        .await;
    assert_eq!(ok.status, StatusCode::NO_CONTENT);
    let set_cookie = ok.headers[SET_COOKIE].to_str().unwrap();
    assert!(set_cookie.ends_with("; Secure"), "HTTPS: {set_cookie}");
}

#[tokio::test]
async fn invoke_needs_the_session_and_the_admin_header() {
    let h = harness(false).await;
    let cookie = h.set_up().await;

    let anonymous = h
        .send(
            "POST",
            "/admin/api/invoke/list_printers",
            Some(json!({})),
            ADMIN,
        )
        .await;
    assert_eq!(
        (anonymous.status, anonymous.code()),
        (StatusCode::UNAUTHORIZED, "unauthorized")
    );
    let forged = h
        .send(
            "POST",
            "/admin/api/invoke/list_printers",
            Some(json!({})),
            With {
                csrf: false,
                ..With::session(&cookie)
            },
        )
        .await;
    assert_eq!(forged.status, StatusCode::BAD_REQUEST);
    let stale = h
        .invoke("list_printers", json!({}), "oneosx_admin=00ff")
        .await;
    assert_eq!(stale.status, StatusCode::UNAUTHORIZED);

    // Results are the Tauri command's JSON; unit results are `null`.
    let printers = h.invoke("list_printers", json!({}), &cookie).await;
    assert_eq!(
        (printers.status, printers.body),
        (StatusCode::OK, json!([]))
    );
    assert!(printers.headers.contains_key(SET_COOKIE), "sliding session");
    let overview = h.invoke("get_overview", json!({}), &cookie).await;
    assert_eq!(overview.body["version"], oneosx_print_agent::VERSION);
    let cleared = h
        .invoke("set_default_printer", json!({"id": null}), &cookie)
        .await;
    assert_eq!(
        (cleared.status, cleared.body),
        (StatusCode::OK, Value::Null)
    );

    let settings = h
        .invoke(
            "update_settings",
            json!({"update": {"language": "ja"}}),
            &cookie,
        )
        .await;
    assert_eq!(settings.body["language"], "ja");
    assert!(settings.body.get("autostart").is_none());
    let autostart = h
        .invoke(
            "update_settings",
            json!({"update": {"autostart": true}}),
            &cookie,
        )
        .await;
    assert_eq!(autostart.code(), "bad_request");
    let missing = h.invoke("cancel_job", json!({}), &cookie).await;
    assert_eq!(missing.code(), "bad_request");
    let unknown = h.invoke("quit", json!({}), &cookie).await;
    assert_eq!(
        (unknown.status, unknown.code()),
        (StatusCode::NOT_FOUND, "not_found")
    );
    let job = h
        .invoke("cancel_job", json!({"id": "job_missing"}), &cookie)
        .await;
    assert_eq!(
        (job.status, job.code()),
        (StatusCode::NOT_FOUND, "job_not_found")
    );

    let wrong_current = h
        .invoke(
            "change_admin_password",
            json!({"current": "not it at all", "next": "new password"}),
            &cookie,
        )
        .await;
    assert_eq!(
        (wrong_current.status, wrong_current.code()),
        (StatusCode::UNAUTHORIZED, "admin_auth_failed")
    );
    let changed = h
        .invoke(
            "change_admin_password",
            json!({"current": PASSWORD, "next": "new password"}),
            &cookie,
        )
        .await;
    assert_eq!(
        (changed.status, changed.body),
        (StatusCode::OK, Value::Null)
    );

    let logout = h
        .send(
            "POST",
            "/admin/api/logout",
            Some(json!({})),
            With::session(&cookie),
        )
        .await;
    assert_eq!(logout.status, StatusCode::NO_CONTENT);
    assert!(
        logout.headers[SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    let after = h.invoke("list_printers", json!({}), &cookie).await;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn events_stream_agent_events_to_signed_in_admins_only() {
    let h = harness(false).await;
    let cookie = h.set_up().await;

    let anonymous = h
        .send("GET", "/admin/api/events", None, With::default())
        .await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);

    let request = Request::get("/admin/api/events")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let response = h.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_TYPE], "text/event-stream");
    let mut body = response.into_body();

    h.state
        .agent
        .update_settings(SettingsUpdate {
            language: Some(Some(UiLanguage::Ko)),
            ..Default::default()
        })
        .await
        .unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let text = String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap();
    assert!(text.starts_with("event: agent-event\n"), "{text}");
    let data = text.lines().find_map(|l| l.strip_prefix("data: ")).unwrap();
    let event: Value = serde_json::from_str(data).unwrap();
    assert_eq!(event["type"], "settings");
    assert_eq!(event["settings"]["language"], "ko");

    // Signing out ends the stream at its next event.
    let token = cookie.split_once('=').unwrap().1;
    h.state.admin.logout(token);
    h.state
        .agent
        .update_settings(SettingsUpdate {
            language: Some(None),
            ..Default::default()
        })
        .await
        .unwrap();
    let end = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .unwrap();
    assert!(end.is_none(), "the stream ended");
}

#[tokio::test]
async fn admin_ui_is_served_under_admin() {
    let h = harness(false).await;
    let root = h.send("GET", "/", None, With::default()).await;
    assert_eq!(root.status, StatusCode::FOUND);
    assert_eq!(root.headers[LOCATION], "/admin/");
    let bare = h.send("GET", "/admin", None, With::default()).await;
    assert_eq!(bare.headers[LOCATION], "/admin/");

    let request = Request::get("/admin/").body(Body::empty()).unwrap();
    let index = h.router.clone().oneshot(request).await.unwrap();
    assert_eq!(index.status(), StatusCode::OK);
    assert_eq!(index.headers()[CACHE_CONTROL], "no-cache");
    assert!(index.headers().contains_key(CONTENT_SECURITY_POLICY));
    let traversal = h
        .send(
            "GET",
            "/admin/assets/..%2Findex.html",
            None,
            With::default(),
        )
        .await;
    assert_eq!(traversal.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn print_content_commands_dispatch_like_the_desktop() {
    let h = harness(false).await;
    let cookie = h.set_up().await;

    // The server never opens design requests.
    let design = h.invoke("get_design_request", json!({}), &cookie).await;
    assert_eq!((design.status, design.body), (StatusCode::OK, Value::Null));
    let finish = h
        .invoke(
            "finish_design",
            json!({"id": "dsg_1", "template": null}),
            &cookie,
        )
        .await;
    assert_eq!(
        (finish.status, finish.code()),
        (StatusCode::SERVICE_UNAVAILABLE, "design_unavailable")
    );

    let svg = h
        .invoke(
            "render_barcode",
            json!({"barcode": {"symbology": "qrcode", "value": "oneosx", "widthMm": 20, "heightMm": 20}}),
            &cookie,
        )
        .await;
    assert_eq!(svg.status, StatusCode::OK, "{}", svg.body);
    assert!(svg.body.as_str().unwrap().contains("<svg"), "{}", svg.body);

    let raw = json!({"type": "raw", "data": "eA=="});
    let submit = h
        .invoke("submit_job", json!({"request": {"content": raw}}), &cookie)
        .await;
    assert_eq!(submit.code(), "printer_not_found");
    let calibration = h
        .invoke("print_calibration_page", json!({"id": "sys-0"}), &cookie)
        .await;
    assert_eq!(calibration.code(), "printer_not_found");
    for command in ["job_thumbnail", "job_output"] {
        let missing = h
            .invoke(command, json!({"id": "job_missing"}), &cookie)
            .await;
        assert!(
            missing.status.is_client_error(),
            "{command}: {}",
            missing.body
        );
    }
    let bad = h
        .invoke("preview_job", json!({"request": {}}), &cookie)
        .await;
    assert_eq!(bad.code(), "bad_request");
}

/// A RAW TCP printer that keeps everything it receives.
async fn raw_printer() -> (u16, Arc<std::sync::Mutex<Vec<u8>>>) {
    use tokio::io::AsyncReadExt as _;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let received = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&received);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut bytes = Vec::new();
            let _ = stream.read_to_end(&mut bytes).await;
            sink.lock().unwrap().extend(bytes);
        }
    });
    (port, received)
}

#[tokio::test]
async fn job_output_downloads_need_the_session() {
    let h = harness(false).await;
    let cookie = h.set_up().await;
    let (port, received) = raw_printer().await;
    let printer = h
        .invoke(
            "add_network_printer",
            json!({"printer": {"name": "Label", "host": "127.0.0.1", "port": port}}),
            &cookie,
        )
        .await;
    assert_eq!(printer.status, StatusCode::OK, "{}", printer.body);
    let printer = printer.body["id"].as_str().unwrap().to_owned();

    // "SIZE\r\n\x01" as base64: text plus a control byte.
    let request = json!({"printer": printer, "content": {"type": "raw", "data": "U0laRQ0KAQ=="}});
    let job = h
        .invoke("submit_job", json!({"request": request}), &cookie)
        .await;
    assert_eq!(job.status, StatusCode::OK, "{}", job.body);
    assert_eq!(job.body["source"]["kind"], "local");
    let id = job.body["id"].as_str().unwrap().to_owned();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while h.state.agent.job_output(&id, None).is_err() {
        assert!(tokio::time::Instant::now() < deadline, "no output recorded");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(*received.lock().unwrap(), b"SIZE\r\n\x01");

    let view = h.invoke("job_output", json!({"id": id}), &cookie).await;
    assert_eq!(view.body["kind"], "commands");
    assert_eq!(view.body["size"], 7);
    assert_eq!(view.body["text"], "SIZE\r\n\\x01");
    assert_eq!(view.body["truncated"], false);

    let path = format!("/admin/api/jobs/{id}/output");
    let get = |cookie: Option<&str>| {
        let mut request = Request::get(path.as_str());
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        h.router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
    };
    for denied in [None, Some("oneosx_admin=00ff")] {
        let response = get(denied).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let response = get(Some(&cookie)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert_eq!(headers[CONTENT_TYPE], "application/octet-stream");
    assert_eq!(
        headers[CONTENT_DISPOSITION],
        format!("attachment; filename=\"{id}.prn\"").as_str()
    );
    assert_eq!(headers[CACHE_CONTROL], "no-store");
    assert_eq!(headers[X_CONTENT_TYPE_OPTIONS], "nosniff");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"SIZE\r\n\x01");

    let missing = h
        .send(
            "GET",
            "/admin/api/jobs/job_missing/output",
            None,
            With {
                csrf: false,
                ..With::session(&cookie)
            },
        )
        .await;
    assert!(missing.status.is_client_error());
}

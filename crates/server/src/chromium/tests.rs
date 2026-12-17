use std::fs::{File, OpenOptions};

use super::*;

/// Set in the environment when this test binary plays the browser.
const FAKE_MODE: &str = "ONEOSX_FAKE_BROWSER";
const FAKE_LOG: &str = "ONEOSX_FAKE_LOG";

const PAGE: HtmlPage = HtmlPage {
    width_mm: 80.0,
    height_mm: 120.0,
};

/// Not a test of its own: the fake browsers below run this test binary
/// with only this test selected and `FAKE_MODE` set. It then speaks the
/// DevTools pipe protocol on fds 3 and 4 like Chromium, logging every
/// command it receives as one JSON line.
#[test]
fn fake_browser() {
    let Ok(mode) = std::env::var(FAKE_MODE) else {
        return;
    };
    let log = std::env::var(FAKE_LOG).unwrap();
    serve_fake(&mode, Path::new(&log));
    std::process::exit(0);
}

fn serve_fake(mode: &str, log: &Path) {
    let mut input = BufReader::new(File::open("/dev/fd/3").unwrap());
    let mut output = OpenOptions::new().write(true).open("/dev/fd/4").unwrap();
    let mut log = File::create(log).unwrap();
    if mode == "fail" {
        eprintln!("[7:7:0101/000000.000:WARNING:fontconfig.cc(1)] Fontconfig noise");
        eprintln!("[7:7:0101/000000.000:ERROR:gpu_init.cc(9)] GPU process unavailable");
    }
    let send = |output: &mut File, value: Value| {
        let mut bytes = serde_json::to_vec(&value).unwrap();
        bytes.push(0);
        output.write_all(&bytes).unwrap();
    };
    let mut reads = 0;
    loop {
        let mut message = Vec::new();
        if input.read_until(0, &mut message).unwrap() == 0 {
            return;
        }
        assert_eq!(message.pop(), Some(0), "messages end with NUL");
        let message: Value = serde_json::from_slice(&message).unwrap();
        writeln!(log, "{message}").unwrap();
        if mode == "hang" {
            continue;
        }
        let id = message["id"].clone();
        let result = match message["method"].as_str().unwrap() {
            "Target.createTarget" => json!({"targetId": "T1"}),
            "Target.attachToTarget" => json!({"sessionId": "S1"}),
            "Page.getFrameTree" => json!({"frameTree": {"frame": {"id": "F1"}}}),
            "Page.setDocumentContent" => {
                // The page asks for something; the renderer must refuse it.
                send(
                    &mut output,
                    json!({"method": "Fetch.requestPaused", "sessionId": "S1", "params": {"requestId": "R1"}}),
                );
                json!({})
            }
            "Runtime.evaluate" => json!({"result": {"type": "boolean", "value": true}}),
            "Page.printToPDF" if mode == "fail" => {
                send(
                    &mut output,
                    json!({"id": id, "error": {"code": -32000, "message": "Printing failed"}}),
                );
                continue;
            }
            "Page.printToPDF" => json!({"data": "", "stream": "P1"}),
            "IO.read" => {
                reads += 1;
                if reads == 1 {
                    json!({"base64Encoded": true, "data": STANDARD.encode(b"%PDF-1.7\n"), "eof": false})
                } else {
                    json!({"base64Encoded": false, "data": "%%EOF", "eof": true})
                }
            }
            "Browser.close" => {
                send(&mut output, json!({"id": id, "result": {}}));
                return;
            }
            _ => json!({}),
        };
        send(&mut output, json!({"id": id, "result": result}));
    }
}

struct Fake {
    dir: tempfile::TempDir,
    renderer: ChromiumRenderer,
}

impl Fake {
    /// A browser executable that runs [`fake_browser`] in `mode` and
    /// records its arguments.
    fn new(mode: &str) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-browser");
        let exe = std::env::current_exe().unwrap();
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{args}'\n\
                 {FAKE_MODE}={mode} {FAKE_LOG}='{log}' exec '{exe}' \
                 chromium::tests::fake_browser --exact --nocapture --quiet --test-threads=1\n",
                args = dir.path().join("args.txt").display(),
                log = dir.path().join("protocol.log").display(),
                exe = exe.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            renderer: ChromiumRenderer {
                browser: script,
                snap: None,
            },
            dir,
        }
    }

    fn commands(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("protocol.log"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn args(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("args.txt"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

#[test]
fn prints_over_the_devtools_pipe_and_refuses_page_requests() {
    let fake = Fake::new("ok");
    let pdf = fake
        .renderer
        .render("<p>receipt</p>", PAGE, Duration::from_secs(20))
        .unwrap();
    assert_eq!(pdf, b"%PDF-1.7\n%%EOF");

    let commands = fake.commands();
    let methods: Vec<&str> = commands
        .iter()
        .map(|c| c["method"].as_str().unwrap())
        .collect();
    assert_eq!(
        methods,
        [
            "Target.createTarget",
            "Target.attachToTarget",
            "Fetch.enable",
            "Network.enable",
            "Page.enable",
            "Page.getFrameTree",
            "Page.setDocumentContent",
            "Fetch.failRequest",
            "Runtime.evaluate",
            "Page.printToPDF",
            "IO.read",
            "IO.read",
            "IO.close",
            "Browser.close",
        ]
    );
    for command in &commands {
        let browser_level = matches!(
            command["method"].as_str(),
            Some("Target.createTarget" | "Target.attachToTarget" | "Browser.close")
        );
        let expected = if browser_level {
            Value::Null
        } else {
            json!("S1")
        };
        assert_eq!(command["sessionId"], expected, "{command}");
    }
    let by_method = |method: &str| {
        commands
            .iter()
            .find(|c| c["method"] == method)
            .map(|c| c["params"].clone())
            .unwrap()
    };
    assert_eq!(
        by_method("Fetch.enable"),
        json!({"patterns": [{"urlPattern": "*"}]})
    );
    assert_eq!(
        by_method("Fetch.failRequest"),
        json!({"requestId": "R1", "errorReason": "BlockedByClient"})
    );
    let content = by_method("Page.setDocumentContent");
    assert_eq!(content["frameId"], "F1");
    let html = content["html"].as_str().unwrap();
    assert!(html.contains("<p>receipt</p>"));
    assert!(html.contains("Content-Security-Policy"));
    let print = by_method("Page.printToPDF");
    assert!((print["paperWidth"].as_f64().unwrap() - 80.0 / 25.4).abs() < 1e-6);
    assert!((print["paperHeight"].as_f64().unwrap() - 120.0 / 25.4).abs() < 1e-6);
    for margin in ["marginTop", "marginBottom", "marginLeft", "marginRight"] {
        assert_eq!(print[margin], 0);
    }
    assert_eq!(print["printBackground"], true);
    assert_eq!(print["displayHeaderFooter"], false);
    assert_eq!(print["preferCSSPageSize"], false);
    assert_eq!(print["transferMode"], "ReturnAsStream");
    assert_eq!(by_method("IO.read")["handle"], "P1");

    let args = fake.args();
    for flag in [
        "--headless",
        "--remote-debugging-pipe",
        "--proxy-server=127.0.0.1:9",
        "--proxy-bypass-list=<-loopback>",
        "--host-resolver-rules=MAP * ~NOTFOUND",
    ] {
        assert!(args.iter().any(|arg| arg == flag), "{flag} in {args:?}");
    }
    let profile = args
        .iter()
        .find_map(|arg| arg.strip_prefix("--user-data-dir="))
        .unwrap();
    assert!(
        !Path::new(profile).parent().unwrap().exists(),
        "the work directory is removed"
    );
}

#[test]
fn browser_failures_report_only_its_error_lines() {
    let fake = Fake::new("fail");
    let err = fake
        .renderer
        .render("<p>x</p>", PAGE, Duration::from_secs(20))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::RenderFailed);
    assert!(
        err.message
            .starts_with("Page.printToPDF failed: Printing failed"),
        "{}",
        err.message
    );
    assert!(
        err.message.contains("GPU process unavailable"),
        "{}",
        err.message
    );
    assert!(!err.message.contains("Fontconfig"), "{}", err.message);
}

#[test]
fn a_silent_browser_fails_at_the_timeout() {
    let fake = Fake::new("hang");
    let started = Instant::now();
    let err = fake
        .renderer
        .render("<p>x</p>", PAGE, Duration::from_millis(500))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::RenderFailed);
    assert!(err.message.contains("did not finish"), "{}", err.message);
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn snap_wrappers_are_recognized() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let script = |name: &str, body: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    let wrapper = script(
        "chromium-browser",
        "#!/bin/sh\nexec /snap/bin/chromium \"$@\"\n",
    );
    assert_eq!(snap_name(&wrapper).as_deref(), Some("chromium"));
    let plain = script(
        "chromium",
        "#!/bin/sh\nexec /usr/lib/chromium/chromium \"$@\"\n",
    );
    assert_eq!(snap_name(&plain), None);
    assert_eq!(snap_name(&dir.path().join("missing")), None);
}

#[test]
fn document_gets_csp_and_zero_margins_last() {
    let html = document(
        "<html><head><style>@page{margin:2cm}</style></head><body>x</body></html>",
        HtmlPage {
            width_mm: 100.0,
            height_mm: 150.5,
        },
    );
    assert!(html.contains("Content-Security-Policy"));
    assert!(html.ends_with("<style>@page{size:100mm 150.5mm;margin:0}</style>"));
}

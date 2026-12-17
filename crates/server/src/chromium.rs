//! HTML to PDF with a headless Chromium, Chrome or Edge found on `PATH`,
//! driven over the DevTools protocol on a pipe (`--remote-debugging-pipe`:
//! the browser reads NUL-terminated JSON commands on fd 3 and writes
//! replies and events on fd 4).
//!
//! Nothing goes through files: the document is handed over with
//! `Page.setDocumentContent` and the PDF comes back as a protocol stream, so
//! sandboxed browsers (Snap) that cannot see this process's temporary files
//! work too. Each job runs a fresh browser with a throwaway profile. The
//! document gets the agent's sandboxing CSP (inline content and `data:`
//! URLs only), every request the page still makes is failed through the
//! `Fetch` domain, and the browser is cut off from the network on top of
//! that: all traffic goes to a dead proxy and no host name resolves.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use oneosx_print_agent::error::{AgentError, ErrorCode};
use oneosx_print_agent::render::{HtmlPage, HtmlRenderer, sandbox_html};
use serde_json::{Value, json};

use crate::pipe_fds;

/// Executable names tried in order; non-Snap installs win over Snap ones.
const CANDIDATES: &[&str] = &[
    "chromium",
    "chromium-browser",
    "google-chrome-stable",
    "google-chrome",
    "microsoft-edge-stable",
    "microsoft-edge",
];
/// Largest protocol message accepted from the browser (one `IO.read` chunk
/// is about 1.4 MB of base64).
const MAX_MESSAGE_BYTES: u64 = 16 * 1024 * 1024;
/// Bytes requested per `IO.read`.
const READ_CHUNK: u32 = 1024 * 1024;
const MAX_PDF_BYTES: usize = 256 * 1024 * 1024;
/// Time the browser gets to exit after `Browser.close` before it is killed.
const CLOSE_GRACE: Duration = Duration::from_secs(2);
/// How often the watchdog checks the browser process.
const POLL: Duration = Duration::from_millis(50);
/// Browser `ERROR` log lines kept for the job error, in characters.
const LOG_LIMIT: usize = 300;
/// Resolves once the document and its fonts have loaded.
const LOADED: &str = "new Promise(resolve => { \
     const ready = () => (document.fonts ? document.fonts.ready : Promise.resolve()) \
       .then(() => resolve(true)); \
     if (document.readyState === 'complete') ready(); \
     else addEventListener('load', ready, { once: true }); })";

pub struct ChromiumRenderer {
    browser: PathBuf,
    /// Snap name when the browser is a Snap command.
    snap: Option<String>,
}

impl ChromiumRenderer {
    /// The first supported browser on `PATH`, preferring non-Snap installs.
    pub fn find() -> Option<Self> {
        let path = std::env::var_os("PATH")?;
        let found: Vec<(PathBuf, Option<String>)> = std::env::split_paths(&path)
            .flat_map(|dir| CANDIDATES.iter().map(move |name| dir.join(name)))
            .filter(|candidate| is_executable(candidate))
            .map(|candidate| {
                let snap = snap_name(&candidate);
                (candidate, snap)
            })
            .collect();
        let index = found
            .iter()
            .position(|(_, snap)| snap.is_none())
            .unwrap_or(0);
        let (browser, snap) = found.into_iter().nth(index)?;
        Some(Self { browser, snap })
    }

    pub fn browser(&self) -> &Path {
        &self.browser
    }

    /// Where the throwaway profile goes. Snap confinement only lets the
    /// browser see its own non-hidden directories, so a Snap browser gets
    /// it under `~/snap/<name>/common/`.
    fn work_parent(&self) -> Result<PathBuf, AgentError> {
        match &self.snap {
            None => Ok(std::env::temp_dir()),
            Some(name) => dirs::home_dir()
                .map(|home| home.join("snap").join(name).join("common"))
                .ok_or_else(|| render_failed("a Snap browser needs a home directory")),
        }
    }
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    use std::os::unix::fs::PermissionsExt as _;
    metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
}

/// The Snap behind `path`: a `/snap/bin/<name>` command (a link to
/// `/usr/bin/snap`), or a wrapper script that runs one (Ubuntu's
/// `/usr/bin/chromium-browser`).
fn snap_name(path: &Path) -> Option<String> {
    let real = path.canonicalize().ok()?;
    // `/usr/bin/snap` itself may resolve further (to `/usr/lib/snapd/snapd`
    // on Ubuntu), so the command's own location decides.
    if path.starts_with("/snap/bin") || real.starts_with("/snap") || real.ends_with("snap") {
        let name = path.file_name()?.to_str()?;
        return Some(name.split('.').next().unwrap_or(name).to_owned());
    }
    let mut head = [0u8; 4096];
    let read = std::fs::File::open(&real)
        .and_then(|mut file| file.read(&mut head))
        .unwrap_or(0);
    let head = String::from_utf8_lossy(&head[..read]);
    if !head.starts_with("#!") {
        return None;
    }
    let rest = &head[head.find("/snap/bin/")? + "/snap/bin/".len()..];
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    (!name.is_empty()).then_some(name)
}

impl HtmlRenderer for ChromiumRenderer {
    fn render(&self, html: &str, page: HtmlPage, timeout: Duration) -> Result<Vec<u8>, AgentError> {
        if !(page.width_mm.is_finite()
            && page.height_mm.is_finite()
            && page.width_mm > 0.0
            && page.height_mm > 0.0)
        {
            return Err(render_failed("the HTML page size must be positive"));
        }
        let deadline = Instant::now() + timeout;
        let work = WorkDir::create(&self.work_parent()?)?;
        let mut browser =
            Browser::start(&self.browser, self.snap.is_some(), work.path(), deadline)?;
        let printed = browser.print(&document(html, page), page);
        let log = browser.finish();
        printed.map_err(|err| {
            let err = if Instant::now() >= deadline {
                format!("the browser did not finish within {} s", timeout.as_secs_f32())
            } else {
                err
            };
            tracing::warn!(browser = %self.browser.display(), error = %err, log = %log, "headless browser failed");
            render_failed(if log.is_empty() {
                err
            } else {
                format!("{err} ({log})")
            })
        })
    }
}

/// The sandboxed document; its margins are forced to zero (the page size
/// comes from `Page.printToPDF`).
fn document(html: &str, page: HtmlPage) -> String {
    format!(
        "{}<style>@page{{size:{}mm {}mm;margin:0}}</style>",
        sandbox_html(html),
        page.width_mm,
        page.height_mm
    )
}

fn browser_args(work: &Path) -> Vec<std::ffi::OsString> {
    let mut profile = std::ffi::OsString::from("--user-data-dir=");
    profile.push(work.join("profile"));
    let mut args: Vec<std::ffi::OsString> = [
        "--headless",
        "--remote-debugging-pipe",
        "--disable-gpu",
        "--disable-dev-shm-usage",
        "--disable-extensions",
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-default-apps",
        "--disable-sync",
        "--no-first-run",
        "--no-default-browser-check",
        "--mute-audio",
        "--hide-scrollbars",
        // No network: everything, loopback included, goes to a closed port
        // and no host name resolves.
        "--proxy-server=127.0.0.1:9",
        "--proxy-bypass-list=<-loopback>",
        "--host-resolver-rules=MAP * ~NOTFOUND",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    args.push(profile);
    args
}

/// A running headless browser and its DevTools pipe.
struct Browser {
    to_browser: std::io::PipeWriter,
    incoming: mpsc::Receiver<Result<Value, String>>,
    next_id: u64,
    deadline: Instant,
    watchdog: Watchdog,
    stderr: JoinHandle<String>,
}

impl Browser {
    fn start(
        executable: &Path,
        snap: bool,
        work: &Path,
        deadline: Instant,
    ) -> Result<Self, AgentError> {
        let pipe_failed =
            |err: std::io::Error| render_failed(format!("cannot create a pipe: {err}"));
        let (browser_reads, to_browser) = std::io::pipe().map_err(pipe_failed)?;
        let (from_browser, browser_writes) = std::io::pipe().map_err(pipe_failed)?;
        let mut command = Command::new(executable);
        command
            .args(browser_args(work))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if !snap {
            // No session bus: avoids D-Bus connection attempts and noise.
            // Not for a Snap: its launcher exits (status 46) without one.
            // Keeps the browser's own files (NSS database, font cache) out
            // of the service account's home. A Snap needs the real home.
            command
                .env("DBUS_SESSION_BUS_ADDRESS", "disabled:")
                .env("HOME", work)
                .env("XDG_CONFIG_HOME", work)
                .env("XDG_CACHE_HOME", work);
        }
        pipe_fds::pass_as_3_and_4(&mut command, &browser_reads, &browser_writes);
        let mut child = command.spawn().map_err(|err| {
            render_failed(format!("cannot start {}: {err}", executable.display()))
        })?;
        // Only the browser holds its ends now, so its exit ends our reads.
        drop((browser_reads, browser_writes));
        let stderr = child.stderr.take();
        Ok(Self {
            to_browser,
            incoming: spawn_reader(from_browser),
            next_id: 1,
            deadline,
            watchdog: Watchdog::spawn(child, deadline),
            stderr: spawn_log_reader(stderr),
        })
    }

    /// Loads `html` into a new page and prints it.
    fn print(&mut self, html: &str, page: HtmlPage) -> Result<Vec<u8>, String> {
        let target = self.call("Target.createTarget", json!({"url": "about:blank"}), None)?;
        let target_id = text(&target, "/targetId")?;
        let attached = self.call(
            "Target.attachToTarget",
            json!({"targetId": target_id, "flatten": true}),
            None,
        )?;
        let session = text(&attached, "/sessionId")?;
        let session = Some(session.as_str());
        self.call(
            "Fetch.enable",
            json!({"patterns": [{"urlPattern": "*"}]}),
            session,
        )?;
        self.call("Network.enable", json!({}), session)?;
        self.call("Page.enable", json!({}), session)?;
        let tree = self.call("Page.getFrameTree", json!({}), session)?;
        let frame_id = text(&tree, "/frameTree/frame/id")?;
        self.call(
            "Page.setDocumentContent",
            json!({"frameId": frame_id, "html": html}),
            session,
        )?;
        self.call(
            "Runtime.evaluate",
            json!({"expression": LOADED, "awaitPromise": true, "returnByValue": true}),
            session,
        )?;
        let printed = self.call(
            "Page.printToPDF",
            json!({
                "paperWidth": f64::from(page.width_mm) / 25.4,
                "paperHeight": f64::from(page.height_mm) / 25.4,
                "marginTop": 0,
                "marginBottom": 0,
                "marginLeft": 0,
                "marginRight": 0,
                "printBackground": true,
                "displayHeaderFooter": false,
                "preferCSSPageSize": false,
                "transferMode": "ReturnAsStream",
            }),
            session,
        )?;
        let stream = text(&printed, "/stream")?;
        let mut pdf = Vec::new();
        loop {
            let chunk = self.call(
                "IO.read",
                json!({"handle": stream, "size": READ_CHUNK}),
                session,
            )?;
            let data = chunk.get("data").and_then(Value::as_str).unwrap_or("");
            if chunk.get("base64Encoded").and_then(Value::as_bool) == Some(true) {
                let bytes = STANDARD
                    .decode(data)
                    .map_err(|err| format!("the PDF stream is not base64: {err}"))?;
                pdf.extend_from_slice(&bytes);
            } else {
                pdf.extend_from_slice(data.as_bytes());
            }
            if pdf.len() > MAX_PDF_BYTES {
                return Err(format!("the PDF exceeds {MAX_PDF_BYTES} bytes"));
            }
            if chunk.get("eof").and_then(Value::as_bool) != Some(false) {
                break;
            }
        }
        self.call("IO.close", json!({"handle": stream}), session)?;
        Ok(pdf)
    }

    /// Sends a command and waits for its reply, answering events meanwhile.
    fn call(
        &mut self,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Result<Value, String> {
        let id = self.send(method, params, session)?;
        loop {
            let mut message = self.receive()?;
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(error) = message.get("error") {
                    let detail = error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error");
                    return Err(format!("{method} failed: {detail}"));
                }
                return Ok(message
                    .get_mut("result")
                    .map(Value::take)
                    .unwrap_or_default());
            }
            self.on_event(&message)?;
        }
    }

    fn on_event(&mut self, message: &Value) -> Result<(), String> {
        let session = message.get("sessionId").and_then(Value::as_str);
        match message.get("method").and_then(Value::as_str) {
            // Every request the page makes is refused.
            Some("Fetch.requestPaused") => {
                let request_id = message
                    .pointer("/params/requestId")
                    .cloned()
                    .unwrap_or_default();
                self.send(
                    "Fetch.failRequest",
                    json!({"requestId": request_id, "errorReason": "BlockedByClient"}),
                    session,
                )?;
                Ok(())
            }
            Some("Target.targetCrashed" | "Inspector.targetCrashed") => {
                Err("the page crashed".to_owned())
            }
            Some("Target.detachedFromTarget") => Err("the page closed".to_owned()),
            _ => Ok(()),
        }
    }

    fn send(&mut self, method: &str, params: Value, session: Option<&str>) -> Result<u64, String> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            message["sessionId"] = Value::from(session);
        }
        let mut bytes = serde_json::to_vec(&message).map_err(|err| err.to_string())?;
        bytes.push(0);
        self.to_browser
            .write_all(&bytes)
            .map_err(|err| format!("the browser stopped reading: {err}"))?;
        Ok(id)
    }

    fn receive(&mut self) -> Result<Value, String> {
        let wait = self.deadline.saturating_duration_since(Instant::now());
        match self.incoming.recv_timeout(wait) {
            Ok(message) => message,
            Err(mpsc::RecvTimeoutError::Timeout) => Err("timed out".to_owned()),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("the browser exited".to_owned()),
        }
    }

    /// Closes the browser (killing it if it lingers) and returns its error
    /// log lines.
    fn finish(mut self) -> String {
        // Closing the pipe alone also makes Chromium exit.
        let _ = self.send("Browser.close", json!({}), None);
        let Self {
            to_browser,
            watchdog,
            stderr,
            ..
        } = self;
        drop(to_browser);
        watchdog.finish(CLOSE_GRACE);
        stderr.join().unwrap_or_default()
    }
}

/// Extracts a string at a JSON pointer of a reply.
fn text(value: &Value, pointer: &str) -> Result<String, String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("unexpected reply from the browser: {value}"))
}

/// Reads NUL-terminated JSON messages from the browser until it closes the
/// pipe.
fn spawn_reader(from_browser: std::io::PipeReader) -> mpsc::Receiver<Result<Value, String>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(from_browser);
        loop {
            let mut message = Vec::new();
            let read = (&mut reader)
                .take(MAX_MESSAGE_BYTES + 1)
                .read_until(0, &mut message);
            let parsed = match read {
                Ok(0) => return,
                Ok(_) if message.last() == Some(&0) => {
                    message.pop();
                    serde_json::from_slice(&message)
                        .map_err(|err| format!("invalid message from the browser: {err}"))
                }
                // Cut off: either too long or the browser died mid-message.
                Ok(_) if message.len() as u64 > MAX_MESSAGE_BYTES => {
                    Err("a message from the browser is too large".to_owned())
                }
                Ok(_) => return,
                Err(err) => Err(format!("cannot read from the browser: {err}")),
            };
            let failed = parsed.is_err();
            if sender.send(parsed).is_err() || failed {
                return;
            }
        }
    });
    receiver
}

/// Collects the browser's `ERROR` log lines (stripped of their
/// `[pid:tid:time:ERROR:file(line)]` prefix), at most [`LOG_LIMIT`]
/// characters. Everything else it prints is noise for the job.
fn spawn_log_reader(stderr: Option<ChildStderr>) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let Some(stderr) = stderr else {
            return String::new();
        };
        let mut reader = BufReader::new(stderr);
        let mut kept = String::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let text = String::from_utf8_lossy(&line);
            if !text.contains("ERROR") || kept.chars().count() >= LOG_LIMIT {
                continue;
            }
            let message = text
                .split_once("] ")
                .map_or(&*text, |(_, rest)| rest)
                .trim();
            if !kept.is_empty() {
                kept.push_str(" | ");
            }
            kept.push_str(message);
        }
        match kept.char_indices().nth(LOG_LIMIT) {
            Some((end, _)) => format!("{}…", &kept[..end]),
            None => kept,
        }
    })
}

/// Owns the browser process: kills it at the deadline, or after a grace
/// period once the job is done, and reaps it.
struct Watchdog {
    finish: mpsc::Sender<Duration>,
    thread: JoinHandle<()>,
}

impl Watchdog {
    fn spawn(mut child: Child, deadline: Instant) -> Self {
        let (finish, finished) = mpsc::channel::<Duration>();
        let thread = std::thread::spawn(move || {
            let mut kill_at = deadline;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) => {}
                    Err(_) => break,
                }
                let now = Instant::now();
                if now >= kill_at {
                    break;
                }
                match finished.recv_timeout(POLL.min(kill_at - now)) {
                    Ok(grace) => kill_at = kill_at.min(Instant::now() + grace),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        });
        Self { finish, thread }
    }

    /// Gives the browser `grace` to exit, then kills it; returns once it is
    /// gone.
    fn finish(self, grace: Duration) {
        let _ = self.finish.send(grace);
        let _ = self.thread.join();
    }
}

fn render_failed(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::RenderFailed, message)
}

/// A private temporary directory, removed with everything in it on drop.
struct WorkDir(PathBuf);

impl WorkDir {
    fn create(parent: &Path) -> Result<Self, AgentError> {
        let mut name = [0u8; 12];
        getrandom::fill(&mut name)
            .map_err(|err| render_failed(format!("system random generator failed: {err}")))?;
        let name: String = name.iter().map(|byte| format!("{byte:02x}")).collect();
        let path = parent.join(format!("oneosx-render-{name}"));
        std::fs::create_dir_all(parent)
            .and_then(|()| {
                std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
                    .create(&path)
            })
            .map_err(|err| render_failed(format!("cannot create {}: {err}", path.display())))?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.0) {
            tracing::warn!(dir = %self.0.display(), error = %err, "cannot remove render directory");
        }
    }
}

#[cfg(test)]
mod tests;

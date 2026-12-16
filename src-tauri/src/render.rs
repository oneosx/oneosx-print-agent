//! HTML to PDF conversion with the platform web view.
//!
//! Contract (`crates/agent/src/render.rs`): `render` is blocking and may be
//! called from a blocking thread. The HTML is self-contained; nothing is
//! loaded from the network or the file system, and the render web view has
//! no IPC access (a plain platform web view, not a Tauri one).

use std::time::Duration;

use oneosx_print_agent::error::{AgentError, ErrorCode};
use oneosx_print_agent::render::{HtmlPage, HtmlRenderer as HtmlRendererContract};
use tauri::AppHandle;

/// Only inline content and `data:` URLs may be used by the document.
/// Enforced by a Content-Security-Policy header/tag (both platforms), and by
/// request interception on Windows.
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; img-src data:; \
     style-src 'unsafe-inline'; font-src data:; media-src data:; \
     script-src 'unsafe-inline'; connect-src 'none'; frame-src 'none'; \
     object-src 'none'; base-uri 'none'; form-action 'none'";

/// The shell's HTML renderer. On Windows it drives a hidden WebView2
/// controller; on macOS (development only) an offscreen WKWebView. Linux has
/// no platform web view backend and fails with `render_failed`.
pub struct HtmlRenderer {
    #[cfg(target_os = "macos")]
    app: AppHandle,
}

impl HtmlRenderer {
    pub fn new(app: &AppHandle) -> Self {
        #[cfg(target_os = "macos")]
        {
            Self { app: app.clone() }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = app;
            Self {}
        }
    }
}

impl HtmlRendererContract for HtmlRenderer {
    fn render(&self, html: &str, page: HtmlPage, timeout: Duration) -> Result<Vec<u8>, AgentError> {
        #[cfg(windows)]
        {
            windows::render(html, page, timeout)
        }
        #[cfg(target_os = "macos")]
        {
            macos::render(&self.app, html, page, timeout)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (html, page, timeout);
            Err(render_failed(
                "HTML rendering is only available on Windows (development builds on macOS)",
            ))
        }
    }
}

fn render_failed(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::RenderFailed, message.into())
}

// Used by the Windows and macOS renderers and the tests; Linux only reports
// that HTML rendering is unsupported.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn valid_page(page: HtmlPage) -> Result<(), AgentError> {
    if page.width_mm.is_finite()
        && page.height_mm.is_finite()
        && page.width_mm > 0.0
        && page.height_mm > 0.0
    {
        Ok(())
    } else {
        Err(render_failed("the HTML page size must be positive"))
    }
}

/// Adds a restrictive Content-Security-Policy to the document. The policy
/// blocks every external request while keeping inline styles, inline scripts
/// and `data:` images/fonts working.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn inject_csp(html: &str) -> String {
    let meta = format!(
        r#"<meta http-equiv="Content-Security-Policy" content="{CONTENT_SECURITY_POLICY}">"#
    );
    if let Some(end) = find_start_tag_end(html, "head") {
        return insert_at(html, end + 1, &meta);
    }
    if let Some(end) = find_start_tag_end(html, "html") {
        return insert_at(html, end + 1, &format!("<head>{meta}</head>"));
    }
    if let Some(end) = find_doctype_end(html) {
        return insert_at(html, end + 1, &meta);
    }
    format!("{meta}{html}")
}

fn insert_at(html: &str, index: usize, text: &str) -> String {
    let (before, after) = html.split_at(index);
    format!("{before}{text}{after}")
}

/// Returns the byte index of the `>` that closes the first start tag named
/// `name`, skipping comments and the contents of `<script>`/`<style>`.
fn find_start_tag_end(html: &str, name: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let name = name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // Skip comments.
        if bytes[i..].starts_with(b"<!--") {
            let rest = &bytes[i + 4..];
            let end = find_bytes(rest, b"-->")?;
            i = i + 4 + end + 3;
            continue;
        }
        if tag_matches(bytes, i + 1, name) {
            let end = find_tag_close(bytes, i + 1 + name.len())?;
            if is_raw_text(name) && !matches!(bytes[end.saturating_sub(1)], b'/') {
                // A raw text element: its contents are not markup.
                if let Some(close) = find_raw_text_close(bytes, end + 1, name) {
                    i = close;
                    continue;
                }
                return None;
            }
            return Some(end);
        }
        for raw in [b"script".as_slice(), b"style".as_slice()] {
            if tag_matches(bytes, i + 1, raw) {
                let end = find_tag_close(bytes, i + 1 + raw.len())?;
                if !matches!(bytes[end.saturating_sub(1)], b'/') {
                    i = find_raw_text_close(bytes, end + 1, raw)?;
                }
                break;
            }
        }
        i += 1;
    }
    None
}

/// Whether `bytes[start..]` starts with the tag name `name` followed by a
/// tag-name boundary.
fn tag_matches(bytes: &[u8], start: usize, name: &[u8]) -> bool {
    let end = start + name.len();
    end <= bytes.len()
        && bytes[start..end].eq_ignore_ascii_case(name)
        && (end == bytes.len() || matches!(bytes[end], b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/'))
}

fn is_raw_text(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b"script") || name.eq_ignore_ascii_case(b"style")
}

fn find_tag_close(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    let mut quote = None;
    while i < bytes.len() {
        let byte = bytes[i];
        match quote {
            Some(q) if byte == q => quote = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'>' => return Some(i),
            None => {}
        }
        i += 1;
    }
    None
}

/// Finds the `>` of the closing tag `</name...>` starting at `from`.
fn find_raw_text_close(bytes: &[u8], from: usize, name: &[u8]) -> Option<usize> {
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'<' && i + 2 + name.len() <= bytes.len() && bytes[i + 1] == b'/' {
            let end = i + 2 + name.len();
            if bytes[i + 2..end].eq_ignore_ascii_case(name) {
                return find_tag_close(bytes, end);
            }
        }
        i += 1;
    }
    None
}

fn find_doctype_end(html: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    const DOCTYPE: &[u8] = b"<!doctype";
    if bytes.len() < i + DOCTYPE.len() || !bytes[i..i + DOCTYPE.len()].eq_ignore_ascii_case(DOCTYPE)
    {
        return None;
    }
    find_tag_close(bytes, i + DOCTYPE.len())
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(windows)]
mod windows {
    // FFI wrappers are the only place unsafe code is allowed (see AGENTS.md).
    #![allow(unsafe_code)]

    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{self, Receiver, TryRecvError};
    use std::time::{Duration, Instant};

    use oneosx_print_agent::error::AgentError;
    use oneosx_print_agent::render::HtmlPage;
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    use webview2_com::{
        CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
        CreateCoreWebView2EnvironmentCompletedHandler, NavigationCompletedEventHandler,
        NavigationStartingEventHandler, NewWindowRequestedEventHandler, PrintToPdfCompletedHandler,
        WebResourceRequestedEventHandler, take_pwstr,
    };
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, IStream,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
        PeekMessageW, RegisterClassExW, TranslateMessage, WINDOW_EX_STYLE, WNDCLASSEXW, WS_POPUP,
    };
    use windows::core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, w};

    use super::{inject_csp, render_failed, valid_page};

    /// WebView2 user data and PDF output of one render live in one temp
    /// directory that is removed when the render finishes.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Result<(Self, PathBuf), AgentError> {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "oneosx-print-agent-render-{}-{id}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).map_err(|err| {
                render_failed(format!("cannot create the WebView2 data directory: {err}"))
            })?;
            let pdf = dir.join("output.pdf");
            Ok((Self(dir), pdf))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct ComGuard;

    impl ComGuard {
        fn init() -> Result<Self, AgentError> {
            // SAFETY: CoInitializeEx accepts a null reserved pointer; a fresh
            // thread is initialized as an STA, which WebView2 requires.
            let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if result.is_ok() {
                Ok(Self)
            } else {
                Err(render_failed(format!(
                    "cannot initialize COM for WebView2: {}",
                    windows::core::Error::from(result)
                )))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            // SAFETY: balanced with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    }

    struct HiddenWindow(HWND);

    impl HiddenWindow {
        fn new(width: i32, height: i32) -> Result<Self, AgentError> {
            // SAFETY: GetModuleHandleW(null) returns the executable's module
            // handle; WNDCLASSEXW is fully initialized and its strings are
            // static.
            let instance = unsafe { GetModuleHandleW(None) }.map_or_else(
                |err| {
                    Err(render_failed(format!(
                        "cannot get the module handle: {err}"
                    )))
                },
                |module| Ok(HINSTANCE(module.0)),
            )?;
            let class_name = w!("OneosxHtmlRender");
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: class_name,
                ..Default::default()
            };
            // SAFETY: `class` lives for the call; registering the same class
            // twice (parallel renders) fails harmlessly and the window can
            // still be created on the existing class.
            unsafe {
                let _ = RegisterClassExW(&class);
            }
            // SAFETY: the class is registered above; the window is a hidden
            // popup that owns no resources beyond its handle.
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    class_name,
                    PCWSTR::null(),
                    WS_POPUP,
                    0,
                    0,
                    width,
                    height,
                    None,
                    None,
                    Some(instance),
                    None,
                )
            }
            .map_err(|err| render_failed(format!("cannot create the render window: {err}")))?;
            Ok(Self(hwnd))
        }

        fn hwnd(&self) -> HWND {
            self.0
        }
    }

    impl Drop for HiddenWindow {
        fn drop(&mut self) {
            // SAFETY: the handle was created by CreateWindowExW and is not
            // used after this point.
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    struct ControllerGuard(ICoreWebView2Controller);

    impl Drop for ControllerGuard {
        fn drop(&mut self) {
            // SAFETY: closes the controller before the host window is
            // destroyed (the field is released afterwards by COM).
            let _ = unsafe { self.0.Close() };
        }
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: delegates to the default window procedure.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    pub(super) fn render(
        html: &str,
        page: HtmlPage,
        timeout: Duration,
    ) -> Result<Vec<u8>, AgentError> {
        valid_page(page)?;
        let html = inject_csp(html);
        let width_mm = page.width_mm;
        let height_mm = page.height_mm;
        let thread = std::thread::Builder::new()
            .name("html-render".to_owned())
            .spawn(move || render_on_thread(html, width_mm, height_mm, timeout))
            .map_err(|err| render_failed(format!("cannot start the renderer thread: {err}")))?;
        thread
            .join()
            .map_err(|_| render_failed("the renderer thread panicked"))?
    }

    fn render_on_thread(
        html: String,
        width_mm: f32,
        height_mm: f32,
        timeout: Duration,
    ) -> Result<Vec<u8>, AgentError> {
        // Declared first so it is dropped last, after COM objects and the
        // window are gone.
        let (temp, pdf_path) = TempDir::new()?;
        let _com = ComGuard::init()?;
        let px_width = mm_to_px(width_mm);
        let px_height = mm_to_px(height_mm);
        let window = HiddenWindow::new(px_width, px_height)?;
        let deadline = deadline_after(timeout);

        let env = create_environment(temp.path(), deadline)?;
        let controller = create_controller(&env, window.hwnd(), deadline)?;
        let controller = ControllerGuard(controller);
        // SAFETY: the controller is valid and on this thread.
        let webview = unsafe { controller.0.CoreWebView2() }
            .map_err(|err| render_failed(format!("cannot get the WebView2: {err}")))?;
        // SAFETY: the controller is visible but its window is hidden; the
        // bounds are the page size in CSS pixels at 96 dpi.
        unsafe {
            controller.0.SetBounds(RECT {
                left: 0,
                top: 0,
                right: px_width,
                bottom: px_height,
            })
        }
        .map_err(|err| render_failed(format!("cannot size the WebView2: {err}")))?;

        configure_webview(&webview, &env)?;
        wait_for_load(&webview, html, deadline)?;

        let settings = unsafe {
            env.cast::<ICoreWebView2Environment6>()
                .map_err(|err| render_failed(format!("WebView2 is too old to print: {err}")))?
                .CreatePrintSettings()
        }
        .map_err(|err| render_failed(format!("cannot create print settings: {err}")))?;
        let width_in = f64::from(width_mm) / 25.4;
        let height_in = f64::from(height_mm) / 25.4;
        let orientation = if width_in > height_in {
            COREWEBVIEW2_PRINT_ORIENTATION_LANDSCAPE
        } else {
            COREWEBVIEW2_PRINT_ORIENTATION_PORTRAIT
        };
        // SAFETY: all setters validate their values; the page size is
        // positive (checked by `valid_page`).
        unsafe {
            settings
                .SetOrientation(orientation)
                .and_then(|()| settings.SetPageWidth(width_in))
                .and_then(|()| settings.SetPageHeight(height_in))
                .and_then(|()| settings.SetMarginTop(0.0))
                .and_then(|()| settings.SetMarginBottom(0.0))
                .and_then(|()| settings.SetMarginLeft(0.0))
                .and_then(|()| settings.SetMarginRight(0.0))
                .and_then(|()| settings.SetScaleFactor(1.0))
                .and_then(|()| settings.SetShouldPrintBackgrounds(true))
                .and_then(|()| settings.SetShouldPrintHeaderAndFooter(false))
        }
        .map_err(|err| render_failed(format!("cannot configure print settings: {err}")))?;

        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        let handler = PrintToPdfCompletedHandler::create(Box::new(move |result, success| {
            let output = match result {
                Ok(()) if success => Ok(()),
                Ok(()) => Err("PrintToPdf reported failure".to_owned()),
                Err(err) => Err(err.to_string()),
            };
            let _ = tx.send(output);
            Ok(())
        }));
        let webview7 = webview
            .cast::<ICoreWebView2_7>()
            .map_err(|err| render_failed(format!("WebView2 is too old to print: {err}")))?;
        // SAFETY: the callback is invoked on this thread's message loop,
        // which is pumped by `wait`.
        unsafe { webview7.PrintToPdf(&HSTRING::from(pdf_path.as_path()), &settings, &handler) }
            .map_err(|err| render_failed(format!("cannot print to PDF: {err}")))?;
        wait(&rx, deadline, "PDF printing")?;

        let bytes = std::fs::read(&pdf_path)
            .map_err(|err| render_failed(format!("cannot read the printed PDF: {err}")))?;
        if bytes.is_empty() {
            return Err(render_failed("WebView2 produced an empty PDF"));
        }
        Ok(bytes)
    }

    fn mm_to_px(mm: f32) -> i32 {
        // CSS pixels at 96 dpi; clamped so the Win32 window bounds stay valid
        // for absurd inputs.
        (f64::from(mm) / 25.4 * 96.0).round().clamp(1.0, 100_000.0) as i32
    }

    fn deadline_after(timeout: Duration) -> Instant {
        let now = Instant::now();
        now.checked_add(timeout)
            .unwrap_or_else(|| now + Duration::from_secs(3600))
    }

    fn create_environment(
        dir: &Path,
        deadline: Instant,
    ) -> Result<ICoreWebView2Environment, AgentError> {
        let (tx, rx) = mpsc::channel::<Result<ICoreWebView2Environment, String>>();
        let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |result, environment| {
                let output = match (result, environment) {
                    (Ok(()), Some(environment)) => Ok(environment),
                    (Err(err), _) => Err(err.to_string()),
                    (Ok(()), None) => Err("WebView2 returned no environment".to_owned()),
                };
                let _ = tx.send(output);
                Ok(())
            },
        ));
        let options = CoreWebView2EnvironmentOptions::default();
        // SAFETY: the options object is not shared yet; this only writes its
        // browser argument string before it is passed to WebView2.
        unsafe {
            options.set_additional_browser_arguments(
                "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
                 --disable-background-networking --disable-component-update \
                 --disable-sync --no-first-run --disable-extensions"
                    .to_owned(),
            );
        }
        // SAFETY: the option interfaces and callback stay alive for the
        // duration of the call; the user data folder path is NUL-terminated
        // through HSTRING.
        unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                &HSTRING::from(dir),
                &ICoreWebView2EnvironmentOptions::from(options),
                &handler,
            )
        }
        .map_err(|err| render_failed(format!("cannot create WebView2 environment: {err}")))?;
        wait(&rx, deadline, "WebView2 environment")
    }

    fn create_controller(
        env: &ICoreWebView2Environment,
        hwnd: HWND,
        deadline: Instant,
    ) -> Result<ICoreWebView2Controller, AgentError> {
        let (tx, rx) = mpsc::channel::<Result<ICoreWebView2Controller, String>>();
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |result, controller| {
                let output = match (result, controller) {
                    (Ok(()), Some(controller)) => Ok(controller),
                    (Err(err), _) => Err(err.to_string()),
                    (Ok(()), None) => Err("WebView2 returned no controller".to_owned()),
                };
                let _ = tx.send(output);
                Ok(())
            },
        ));
        // SAFETY: the window handle was created on this thread and the
        // callback runs on this thread's message loop.
        unsafe { env.CreateCoreWebView2Controller(hwnd, &handler) }
            .map_err(|err| render_failed(format!("cannot create WebView2 controller: {err}")))?;
        wait(&rx, deadline, "WebView2 controller")
    }

    fn configure_webview(
        webview: &ICoreWebView2,
        env: &ICoreWebView2Environment,
    ) -> Result<(), AgentError> {
        // SAFETY: all calls are valid for a fresh controller on this thread.
        unsafe {
            let settings = webview
                .Settings()
                .map_err(|err| render_failed(format!("cannot read WebView2 settings: {err}")))?;
            settings
                .SetAreDefaultContextMenusEnabled(false)
                .and_then(|()| settings.SetAreDevToolsEnabled(false))
                .and_then(|()| settings.SetIsStatusBarEnabled(false))
                .and_then(|()| settings.SetIsWebMessageEnabled(false))
                .and_then(|()| settings.SetAreDefaultScriptDialogsEnabled(false))
                .and_then(|()| settings.SetAreHostObjectsAllowed(false))
                .and_then(|()| settings.SetIsZoomControlEnabled(false))
                .and_then(|()| settings.SetIsBuiltInErrorPageEnabled(false))
                .map_err(|err| render_failed(format!("cannot harden WebView2 settings: {err}")))?;
        }

        // Block popups (a new window would be visible).
        let mut token = 0i64;
        // SAFETY: the event handler lives for the lifetime of the webview.
        unsafe {
            webview
                .add_NewWindowRequested(
                    &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                        if let Some(args) = args {
                            args.SetHandled(true)?;
                        }
                        Ok(())
                    })),
                    &mut token,
                )
                .map_err(|err| render_failed(format!("cannot intercept WebView2 popups: {err}")))?;
        }

        // Only the initial about:blank document (NavigateToString) may
        // navigate; links, meta refreshes and script redirects are refused.
        let mut token = 0i64;
        // SAFETY: the event handler lives for the lifetime of the webview.
        unsafe {
            webview
                .add_NavigationStarting(
                    &NavigationStartingEventHandler::create(Box::new(|_, args| {
                        let Some(args) = args else {
                            return Ok(());
                        };
                        let mut uri = PWSTR::null();
                        args.Uri(&mut uri)?;
                        let uri = take_pwstr(uri);
                        let uri = uri.to_ascii_lowercase();
                        let allowed = uri.is_empty() || uri.starts_with("about:");
                        if !allowed {
                            args.SetCancel(true)?;
                        }
                        Ok(())
                    })),
                    &mut token,
                )
                .map_err(|err| {
                    render_failed(format!("cannot intercept WebView2 navigations: {err}"))
                })?;
        }

        // Intercept every resource request: only about: and data: URLs are
        // allowed; everything else gets an empty 403 (no network, no file
        // system access).
        let env = env.clone();
        // SAFETY: all calls are valid on this thread; the handler's closures
        // are owned by the webview.
        unsafe {
            webview
                .AddWebResourceRequestedFilter(
                    &HSTRING::from("*"),
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                )
                .map_err(|err| {
                    render_failed(format!("cannot add the WebView2 request filter: {err}"))
                })?;
            let mut token = 0i64;
            webview
                .add_WebResourceRequested(
                    &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                        let Some(args) = args else {
                            return Ok(());
                        };
                        let request = args.Request()?;
                        let mut uri = PWSTR::null();
                        request.Uri(&mut uri)?;
                        let uri = take_pwstr(uri).to_ascii_lowercase();
                        if uri.starts_with("data:") || uri.starts_with("about:") {
                            return Ok(());
                        }
                        let response = env.CreateWebResourceResponse(
                            None::<&IStream>,
                            403,
                            &HSTRING::from("Forbidden"),
                            &HSTRING::from("Content-Type: text/plain"),
                        )?;
                        args.SetResponse(&response)?;
                        Ok(())
                    })),
                    &mut token,
                )
                .map_err(|err| {
                    render_failed(format!("cannot intercept WebView2 requests: {err}"))
                })?;
        }
        Ok(())
    }

    fn wait_for_load(
        webview: &ICoreWebView2,
        html: String,
        deadline: Instant,
    ) -> Result<(), AgentError> {
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        let mut token = 0i64;
        // SAFETY: the handler is owned by the webview and runs on the pumped
        // message loop.
        unsafe {
            webview
                .add_NavigationCompleted(
                    &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                        let output = match args {
                            Some(args) => {
                                let mut success = BOOL::default();
                                match args.IsSuccess(&mut success) {
                                    Ok(()) if success.as_bool() => Ok(()),
                                    Ok(()) => Err("the document failed to load".to_owned()),
                                    Err(err) => Err(err.to_string()),
                                }
                            }
                            None => Err("WebView2 returned no navigation result".to_owned()),
                        };
                        let _ = tx.send(output);
                        Ok(())
                    })),
                    &mut token,
                )
                .map_err(|err| render_failed(format!("cannot watch WebView2 navigation: {err}")))?;
            webview
                .NavigateToString(&HSTRING::from(html))
                .map_err(|err| render_failed(format!("cannot load the HTML: {err}")))?;
        }
        wait(&rx, deadline, "HTML load")
    }

    fn wait<T>(
        rx: &Receiver<Result<T, String>>,
        deadline: Instant,
        what: &str,
    ) -> Result<T, AgentError> {
        loop {
            match rx.try_recv() {
                Ok(Ok(value)) => return Ok(value),
                Ok(Err(message)) => {
                    return Err(render_failed(format!("{what} failed: {message}")));
                }
                Err(TryRecvError::Disconnected) => {
                    return Err(render_failed(format!("{what}: WebView2 stopped")));
                }
                Err(TryRecvError::Empty) => {}
            }
            if Instant::now() >= deadline {
                return Err(render_failed(format!("{what} timed out")));
            }
            pump_messages();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn pump_messages() {
        let mut message = MSG::default();
        // SAFETY: `message` is a valid out-pointer; the loop removes and
        // dispatches every message queued for this thread.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    // FFI wrappers are the only place unsafe code is allowed (see AGENTS.md).
    #![allow(unsafe_code)]

    use std::sync::mpsc::{self, TryRecvError};
    use std::time::{Duration, Instant};

    use block2::{Block, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_foundation::{NSData, NSDate, NSRunLoop, NSString, ns_string};
    use objc2_web_kit::{
        WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate, WKWebView,
        WKWebViewConfiguration,
    };
    use oneosx_print_agent::error::AgentError;
    use oneosx_print_agent::render::HtmlPage;
    use tauri::AppHandle;

    use super::{inject_csp, render_failed, valid_page};

    struct NoIvars;

    define_class!(
        // Only the initial about:blank/data document may load; links, forms
        // and script redirects could otherwise reach the network.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = NoIvars]
        struct NoNavigation;

        unsafe impl NSObjectProtocol for NoNavigation {}

        unsafe impl WKNavigationDelegate for NoNavigation {
            #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
            fn decide_policy(
                &self,
                _web_view: &WKWebView,
                action: &WKNavigationAction,
                decision_handler: &Block<dyn Fn(WKNavigationActionPolicy)>,
            ) {
                let allowed = allowed_navigation(action);
                let policy = if allowed {
                    WKNavigationActionPolicy::Allow
                } else {
                    WKNavigationActionPolicy::Cancel
                };
                // WebKit expects the decision handler to be called exactly
                // once during this callback.
                decision_handler.call((policy,));
            }
        }
    );

    fn allowed_navigation(action: &WKNavigationAction) -> bool {
        // SAFETY: `action` is valid for the callback; `URL` may be nil for a
        // navigation without a URL, which loads nothing.
        let url = unsafe { action.request() }.URL();
        let Some(url) = url else {
            return true;
        };
        let Some(url) = url.absoluteString() else {
            return true;
        };
        let url = url.to_string().to_ascii_lowercase();
        url.is_empty() || url.starts_with("about:") || url.starts_with("data:")
    }

    /// Development-only backend: WKWebView `createPDF`, on the main thread.
    /// It produces one PDF page sized to the requested page (WebKit's PDF
    /// capture does not paginate); the release product is Windows-only.
    pub(super) fn render(
        app: &AppHandle,
        html: &str,
        page: HtmlPage,
        timeout: Duration,
    ) -> Result<Vec<u8>, AgentError> {
        valid_page(page)?;
        let html = inject_csp(html);
        let width_px = f64::from(page.width_mm) / 25.4 * 96.0;
        let height_px = f64::from(page.height_mm) / 25.4 * 96.0;
        let (tx, rx) = mpsc::channel();
        let sender = tx.clone();
        app.run_on_main_thread(move || {
            let result = render_on_main(&html, width_px, height_px, timeout);
            let _ = sender.send(result);
        })
        .map_err(|err| render_failed(format!("cannot reach the main thread: {err}")))?;
        rx.recv_timeout(timeout.saturating_add(Duration::from_secs(1)))
            .map_err(|_| render_failed("HTML rendering timed out"))?
    }

    fn render_on_main(
        html: &str,
        width_px: f64,
        height_px: f64,
        timeout: Duration,
    ) -> Result<Vec<u8>, AgentError> {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| render_failed("HTML rendering must run on the main thread"))?;
        // A fresh configuration has no Tauri IPC handlers.
        // SAFETY: created on the main thread.
        let config = unsafe { WKWebViewConfiguration::new(mtm) };
        let frame = CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(width_px.max(1.0), height_px.max(1.0)),
        );
        // SAFETY: main thread, allocated with the main-thread marker.
        let webview = unsafe {
            WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config)
        };
        let delegate = mtm.alloc::<NoNavigation>().set_ivars(NoIvars);
        // SAFETY: main thread; NSObject's `init` initializes the fresh
        // allocation.
        let delegate: Retained<NoNavigation> = unsafe { msg_send![super(delegate), init] };
        // SAFETY: main thread; the delegate outlives the webview navigation
        // and only implements the navigation policy method.
        unsafe {
            webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            webview.loadHTMLString_baseURL(&NSString::from_str(html), None);
        }
        let now = Instant::now();
        let deadline = now
            .checked_add(timeout)
            .unwrap_or_else(|| now + Duration::from_secs(3600));
        loop {
            // SAFETY: main thread.
            if !unsafe { webview.isLoading() } {
                break;
            }
            if Instant::now() >= deadline {
                return Err(render_failed("HTML load timed out"));
            }
            pump_run_loop(Duration::from_millis(5));
        }
        // Let the final layout commit before capturing the page.
        pump_run_loop(Duration::from_millis(20));

        let (tx, rx) = mpsc::channel();
        let block = RcBlock::new(
            move |data: *mut NSData, error: *mut objc2_foundation::NSError| {
                let result = if !error.is_null() {
                    Err(render_failed("WebKit failed to create a PDF"))
                } else if data.is_null() {
                    Err(render_failed("WebKit returned no PDF data"))
                } else {
                    // SAFETY: WebKit passes a valid NSData for the duration of the callback.
                    let bytes = unsafe { &*data }.to_vec();
                    if bytes.is_empty() {
                        Err(render_failed("WebKit returned an empty PDF"))
                    } else {
                        Ok(bytes)
                    }
                };
                let _ = tx.send(result);
            },
        );
        // SAFETY: main thread; the completion block runs on this run loop,
        // which `pump_run_loop` drives below.
        unsafe {
            webview.createPDFWithConfiguration_completionHandler(None, &block);
        }
        loop {
            match rx.try_recv() {
                Ok(result) => return result,
                Err(TryRecvError::Disconnected) => {
                    return Err(render_failed("WebKit stopped before returning the PDF"));
                }
                Err(TryRecvError::Empty) => {}
            }
            if Instant::now() >= deadline {
                return Err(render_failed("PDF creation timed out"));
            }
            pump_run_loop(Duration::from_millis(5));
        }
    }

    fn pump_run_loop(interval: Duration) {
        let run_loop = NSRunLoop::mainRunLoop();
        let date = NSDate::dateWithTimeIntervalSinceNow(interval.as_secs_f64());
        run_loop.acceptInputForMode_beforeDate(ns_string!("NSDefaultRunLoopMode"), &date);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn csp_meta_count(html: &str) -> usize {
        html.matches("Content-Security-Policy").count()
    }

    #[test]
    fn csp_is_inserted_into_head() {
        let html = "<!doctype html><html><head><title>x</title></head><body>hi</body></html>";
        let result = inject_csp(html);
        assert_eq!(csp_meta_count(&result), 1);
        let head = result.find("<head>").unwrap();
        let meta = result.find("Content-Security-Policy").unwrap();
        let title = result.find("<title>").unwrap();
        assert!(head < meta && meta < title);
    }

    #[test]
    fn csp_handles_attributes_and_case() {
        let html = "<HTML><HEAD lang=\"zh\"><style>p{}</style></HEAD><BODY>x</BODY></HTML>";
        let result = inject_csp(html);
        assert_eq!(csp_meta_count(&result), 1);
        let meta = result.find("Content-Security-Policy").unwrap();
        let style = result.find("<style>").unwrap();
        assert!(meta < style);
    }

    #[test]
    fn csp_adds_head_after_html_when_missing() {
        let html = "<html lang=\"en\"><body>x</body></html>";
        let result = inject_csp(html);
        assert_eq!(csp_meta_count(&result), 1);
        assert!(result.contains("<head><meta"));
        assert!(result.ends_with("<body>x</body></html>"));
    }

    #[test]
    fn csp_follows_doctype_for_fragments() {
        let html = "<!doctype html><div>x</div>";
        let result = inject_csp(html);
        assert_eq!(csp_meta_count(&result), 1);
        assert!(result.starts_with("<!doctype html><meta"));
    }

    #[test]
    fn csp_is_prepended_without_any_wrapper() {
        let html = "<div>x</div>";
        let result = inject_csp(html);
        assert_eq!(csp_meta_count(&result), 1);
        assert!(result.starts_with("<meta"));
        assert!(result.ends_with("<div>x</div>"));
    }

    #[test]
    fn header_and_script_text_are_not_mistaken_for_head() {
        let html = "<head></head><script>const x = \"<head>\";</script><header>h</header>";
        let result = inject_csp(html);
        assert_eq!(csp_meta_count(&result), 1);
        let meta = result.find("Content-Security-Policy").unwrap();
        let script = result.find("<script>").unwrap();
        assert!(meta < script);
        let head_close = result.find("</head>").unwrap();
        assert!(meta < head_close);
    }

    #[test]
    fn comment_with_head_is_ignored() {
        let html = "<!-- <head> --><html><head></head></html>";
        let result = inject_csp(html);
        assert_eq!(csp_meta_count(&result), 1);
        let comment = result.find("<!--").unwrap();
        let meta = result.find("Content-Security-Policy").unwrap();
        assert!(comment < meta);
    }

    #[test]
    fn script_text_before_head_is_not_markup() {
        let html = "<script>const fake = \"<head>\";</script><head><title>x</title></head>";
        let result = inject_csp(html);
        assert_eq!(csp_meta_count(&result), 1);
        let meta = result.find("Content-Security-Policy").unwrap();
        let script_end = result.find("</script>").unwrap();
        assert!(meta > script_end);
        assert!(meta < result.find("<title>").unwrap());
    }

    #[test]
    fn non_positive_page_is_rejected() {
        for page in [
            HtmlPage {
                width_mm: 0.0,
                height_mm: 10.0,
            },
            HtmlPage {
                width_mm: 10.0,
                height_mm: -1.0,
            },
        ] {
            assert!(valid_page(page).is_err());
        }
    }
}

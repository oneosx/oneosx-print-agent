//! HTML to PDF conversion with the platform web view.
//!
//! Contract (`crates/agent/src/render.rs`): `render` is blocking and may be
//! called from a blocking thread. The HTML is self-contained; nothing is
//! loaded from the network or the file system, and the render web view has
//! no IPC access (a plain platform web view, not a Tauri one). Every
//! backend loads the document through
//! [`oneosx_print_agent::render::sandbox_html`] and also blocks requests at
//! the engine level.

use std::time::Duration;

use oneosx_print_agent::error::{AgentError, ErrorCode};
use oneosx_print_agent::render::{HtmlPage, HtmlRenderer as HtmlRendererContract};
use tauri::AppHandle;

/// The shell's HTML renderer: a hidden WebView2 controller on Windows, an
/// offscreen WKWebView on macOS and a hidden WebKitGTK web view on Linux.
pub struct HtmlRenderer {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    app: AppHandle,
}

impl HtmlRenderer {
    pub fn new(app: &AppHandle) -> Self {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            Self { app: app.clone() }
        }
        #[cfg(windows)]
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
        #[cfg(target_os = "linux")]
        {
            linux::render(&self.app, html, page, timeout)
        }
    }
}

fn render_failed(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::RenderFailed, message.into())
}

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

#[cfg(windows)]
mod windows {
    // FFI wrappers are the only place unsafe code is allowed (see AGENTS.md).
    #![allow(unsafe_code)]

    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::mpsc::{self, Receiver, TryRecvError};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use oneosx_print_agent::error::AgentError;
    use oneosx_print_agent::render::{HtmlPage, sandbox_html};
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    use webview2_com::{
        AddScriptToExecuteOnDocumentCreatedCompletedHandler, CoreWebView2EnvironmentOptions,
        CreateCoreWebView2ControllerCompletedHandler,
        CreateCoreWebView2EnvironmentCompletedHandler, ExecuteScriptCompletedHandler,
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
    use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, w};

    use super::{render_failed, valid_page};

    /// A loopback proxy that answers every request with 403. WebView2 sends
    /// all HTTP(S) traffic through it (including loopback, because the bypass
    /// list removes the implicit loopback exception), so requests that skip
    /// `WebResourceRequested`, such as frame navigations and speculative
    /// connections, cannot reach their destination.
    struct BlockingProxy {
        port: u16,
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl BlockingProxy {
        fn start() -> Result<Self, AgentError> {
            let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|err| {
                render_failed(format!("cannot start the HTML render proxy: {err}"))
            })?;
            listener.set_nonblocking(true).map_err(|err| {
                render_failed(format!("cannot configure the HTML render proxy: {err}"))
            })?;
            let port = listener
                .local_addr()
                .map_err(|err| {
                    render_failed(format!("cannot read the HTML render proxy address: {err}"))
                })?
                .port();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_thread = Arc::clone(&stop);
            let thread = std::thread::Builder::new()
                .name("oneosx-render-proxy".to_owned())
                .spawn(move || {
                    while !stop_thread.load(Ordering::Relaxed) {
                        match listener.accept() {
                            Ok((mut stream, _)) => {
                                let _ = stream.set_nonblocking(false);
                                let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                                let mut buffer = [0u8; 512];
                                let _ = stream.read(&mut buffer);
                                let _ = stream.write_all(
                                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                let _ = stream.flush();
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(_) => break,
                        }
                    }
                })
                .map_err(|err| {
                    render_failed(format!("cannot launch the HTML render proxy: {err}"))
                })?;
            Ok(Self {
                port,
                stop,
                thread: Some(thread),
            })
        }

        fn port(&self) -> u16 {
            self.port
        }
    }

    impl Drop for BlockingProxy {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    /// Only the document itself (NavigateToString: `about:blank`, `data:` or
    /// no URI) may load; links, meta refreshes and script redirects are
    /// refused.
    fn navigation_allowed(
        args: &ICoreWebView2NavigationStartingEventArgs,
    ) -> windows::core::Result<bool> {
        let mut uri = PWSTR::null();
        // SAFETY: `uri` receives a CoTaskMem string that `take_pwstr` frees.
        unsafe { args.Uri(&mut uri)? };
        let uri = take_pwstr(uri).to_ascii_lowercase();
        Ok(uri.is_empty() || uri.starts_with("about:") || uri.starts_with("data:"))
    }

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
        let html = sandbox_html(html);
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
        let proxy = BlockingProxy::start()?;

        let env = create_environment(temp.path(), proxy.port(), deadline)?;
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
        proxy_port: u16,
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
            options.set_additional_browser_arguments(format!(
                "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
                 --disable-background-networking --disable-component-update \
                 --disable-sync --no-first-run --disable-extensions \
                 --proxy-server=http://127.0.0.1:{proxy_port} \
                 --proxy-bypass-list=<-loopback>"
            ));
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
                        if !navigation_allowed(&args)? {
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
            // The legacy `AddWebResourceRequestedFilter` does not intercept
            // iframe requests; the source-kinds overload covers every frame.
            let webview22 = webview.cast::<ICoreWebView2_22>().map_err(|err| {
                render_failed(format!(
                    "WebView2 is too old to block frame requests: {err}"
                ))
            })?;
            webview22
                .AddWebResourceRequestedFilterWithRequestSourceKinds(
                    &HSTRING::from("*"),
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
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

    /// Runs in every document (and frame) before its own scripts. Chromium's
    /// `window.print()` opens a modal print preview that pauses the page, and
    /// nobody can close it in a hidden window; popups and script dialogs are
    /// refused the same way. Marks the document as ours so the old
    /// `about:blank` can never pass for the loaded HTML.
    const DOCUMENT_SCRIPT: &str = r#"(() => {
        const refuse = () => undefined;
        window.print = refuse;
        window.alert = refuse;
        window.confirm = () => false;
        window.prompt = () => null;
        window.open = () => null;
        window.__oneosxRender = true;
    })();"#;

    /// `"ready"` once our document, its subresources and its web fonts have
    /// loaded. `readyState` (not the `load` event) also covers a document
    /// whose loading was stopped by a navigation attempt we refused.
    const READY_PROBE: &str = r#"(window.__oneosxRender === true
        && document.readyState === "complete"
        && (!document.fonts || document.fonts.status === "loaded")) ? "ready" : "wait""#;

    fn wait_for_load(
        webview: &ICoreWebView2,
        html: String,
        deadline: Instant,
    ) -> Result<(), AgentError> {
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        // SAFETY: the handler is invoked on this thread's message loop.
        unsafe {
            webview.AddScriptToExecuteOnDocumentCreated(
                &HSTRING::from(DOCUMENT_SCRIPT),
                &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
                    move |result, _id| {
                        let _ = tx.send(result.map_err(|err| err.to_string()));
                        Ok(())
                    },
                )),
            )
        }
        .map_err(|err| render_failed(format!("cannot prepare the document: {err}")))?;
        wait(&rx, deadline, "document setup")?;

        // SAFETY: the webview is valid and on this thread.
        unsafe { webview.NavigateToString(&HSTRING::from(html)) }
            .map_err(|err| render_failed(format!("cannot load the HTML: {err}")))?;

        loop {
            let (tx, rx) = mpsc::channel::<Result<String, String>>();
            // SAFETY: the handler is invoked on this thread's message loop.
            unsafe {
                webview.ExecuteScript(
                    &HSTRING::from(READY_PROBE),
                    &ExecuteScriptCompletedHandler::create(Box::new(move |result, json| {
                        let _ = tx.send(result.map(|()| json).map_err(|err| err.to_string()));
                        Ok(())
                    })),
                )
            }
            .map_err(|err| render_failed(format!("cannot check the HTML load: {err}")))?;
            // The probe's result is JSON: a quoted string.
            if wait(&rx, deadline, "HTML load")? == "\"ready\"" {
                return Ok(());
            }
            let pause = Instant::now() + Duration::from_millis(25);
            while Instant::now() < pause.min(deadline) {
                pump_messages();
                std::thread::sleep(Duration::from_millis(5));
            }
            if Instant::now() >= deadline {
                return Err(render_failed("HTML load timed out"));
            }
        }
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

    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{self, Sender};
    use std::time::Duration;

    use block2::{Block, RcBlock};
    use dispatch2::DispatchQueue;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{
        AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
    };
    use objc2_app_kit::{
        NSBackingStoreType, NSPrintHeaderAndFooter, NSPrintInfo, NSPrintJobSavingURL,
        NSPrintOperation, NSPrintSaveJob, NSPrintingPaginationMode, NSWindow, NSWindowStyleMask,
    };
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_foundation::{NSError, NSNumber, NSRunLoop, NSString, NSURL};
    use objc2_web_kit::{
        WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
        WKWebView, WKWebViewConfiguration, WKWebsiteDataStore,
    };
    use oneosx_print_agent::error::AgentError;
    use oneosx_print_agent::render::HtmlPage;
    use tauri::AppHandle;

    use super::output::{prepare, read_pdf};
    use super::render_failed;

    /// Main-thread outcome; the PDF itself is read by the waiting thread.
    type Outcome = Result<(), AgentError>;

    /// One render in progress, owned by the main thread.
    struct Job {
        tx: Sender<Outcome>,
        page: HtmlPage,
        pdf: PathBuf,
        window: Retained<NSWindow>,
        webview: Retained<WKWebView>,
        /// Only kept alive: the web view holds its delegate weakly.
        _delegate: Retained<RenderDelegate>,
        /// The `loadHTMLString` navigation; other navigations are blocked
        /// and their failures do not end the render.
        document: Option<Retained<WKNavigation>>,
        printing: bool,
    }

    impl Job {
        fn close(self) {
            // SAFETY: main thread (the job lives in a main-thread registry);
            // the delegate is detached before it is released.
            unsafe {
                self.webview.stopLoading();
                self.webview.setNavigationDelegate(None);
            }
            self.window.close();
        }

        fn is_document(&self, navigation: Option<&WKNavigation>) -> bool {
            match (&self.document, navigation) {
                (Some(document), Some(navigation)) => std::ptr::eq(&**document, navigation),
                // The document's navigation is not known yet while
                // `loadHTMLString` itself reports a failure.
                (None, _) => true,
                (Some(_), None) => false,
            }
        }
    }

    thread_local! {
        static JOBS: RefCell<HashMap<u64, Job>> = RefCell::new(HashMap::new());
    }

    struct DelegateIvars {
        job: u64,
    }

    define_class!(
        // Only the initial about:blank/data document may load; links, forms
        // and script redirects could otherwise reach the network. Also
        // starts printing once the document has loaded.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = DelegateIvars]
        struct RenderDelegate;

        unsafe impl NSObjectProtocol for RenderDelegate {}

        unsafe impl WKNavigationDelegate for RenderDelegate {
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

            #[unsafe(method(webView:didFinishNavigation:))]
            fn did_finish_navigation(
                &self,
                _web_view: &WKWebView,
                navigation: Option<&WKNavigation>,
            ) {
                start_printing(self.ivars().job, navigation);
            }

            #[unsafe(method(webView:didFailNavigation:withError:))]
            fn did_fail_navigation(
                &self,
                _web_view: &WKWebView,
                navigation: Option<&WKNavigation>,
                error: &NSError,
            ) {
                load_failed(self.ivars().job, navigation, error);
            }

            #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
            fn did_fail_provisional_navigation(
                &self,
                _web_view: &WKWebView,
                navigation: Option<&WKNavigation>,
                error: &NSError,
            ) {
                load_failed(self.ivars().job, navigation, error);
            }

            #[unsafe(method(webViewWebContentProcessDidTerminate:))]
            fn web_content_process_did_terminate(&self, _web_view: &WKWebView) {
                finish(
                    self.ivars().job,
                    Err(render_failed("the WebKit web process stopped")),
                );
            }
        }
    );

    impl RenderDelegate {
        fn new(mtm: MainThreadMarker, job: u64) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(DelegateIvars { job });
            // SAFETY: NSObject's `init` initializes the fresh allocation.
            unsafe { msg_send![super(this), init] }
        }
    }

    define_class!(
        // Reports the end of the print operation, which AppKit runs and
        // reports on a print thread of its own. AppKit does not retain it:
        // the operation's context holds a +1 reference, released here, so it
        // outlives the operation even when the job was abandoned earlier.
        #[unsafe(super(NSObject))]
        #[thread_kind = AnyThread]
        #[ivars = DelegateIvars]
        struct PrintDelegate;

        impl PrintDelegate {
            #[unsafe(method(printOperationDidRun:success:contextInfo:))]
            fn print_operation_did_run(
                &self,
                _operation: &AnyObject,
                success: bool,
                context: *mut c_void,
            ) {
                let job = self.ivars().job;
                // Released on the main thread, after this method returned.
                let context = context as usize;
                DispatchQueue::main().exec_async(move || {
                    // SAFETY: `context` is the reference `start_printing`
                    // leaked for this operation; it is taken back exactly
                    // once, here.
                    drop(unsafe { Retained::from_raw(context as *mut PrintDelegate) });
                    let outcome = if success {
                        Ok(())
                    } else {
                        Err(render_failed("WebKit could not print the HTML"))
                    };
                    finish(job, outcome);
                });
            }
        }

        unsafe impl NSObjectProtocol for PrintDelegate {}
    );

    impl PrintDelegate {
        fn new(job: u64) -> Retained<Self> {
            let this = Self::alloc().set_ivars(DelegateIvars { job });
            // SAFETY: NSObject's `init` initializes the fresh allocation.
            unsafe { msg_send![super(this), init] }
        }
    }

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

    /// Prints with WKWebView's print operation (paginated, like a browser),
    /// saved as a PDF without any panel. The main thread is never blocked:
    /// loading and printing report back through the job's delegate, and
    /// this blocking thread waits for the outcome, then reads the PDF.
    pub(super) fn render(
        app: &AppHandle,
        html: &str,
        page: HtmlPage,
        timeout: Duration,
    ) -> Result<Vec<u8>, AgentError> {
        let (html, temp) = prepare(html, page)?;
        let id = next_job_id();
        let pdf = temp.pdf();
        let (tx, rx) = mpsc::channel();
        app.run_on_main_thread(move || {
            if let Err(err) = start(id, &html, page, pdf, &tx) {
                let _ = tx.send(Err(err));
            }
        })
        .map_err(|err| render_failed(format!("cannot reach the main thread: {err}")))?;
        let Ok(outcome) = rx.recv_timeout(timeout) else {
            // The job is torn down; a late outcome has nobody to go to.
            let _ = app.run_on_main_thread(move || {
                finish(id, Err(render_failed("HTML rendering timed out")));
            });
            return Err(render_failed("HTML rendering timed out"));
        };
        outcome?;
        read_pdf(&temp.pdf())
    }

    fn next_job_id() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    fn start(
        id: u64,
        html: &str,
        page: HtmlPage,
        pdf: PathBuf,
        tx: &Sender<Outcome>,
    ) -> Result<(), AgentError> {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| render_failed("HTML rendering must run on the main thread"))?;
        // A fresh configuration has no Tauri IPC handlers; the in-memory
        // data store shares nothing with the UI or other renders.
        // SAFETY: created and configured on the main thread.
        let config = unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            config.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
            config
        };
        // CSS pixels at 96 dpi; printing lays the document out on the paper.
        let frame = CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(mm_to_px(page.width_mm), mm_to_px(page.height_mm)),
        );
        // SAFETY: main thread, allocated with the main-thread marker.
        let webview = unsafe {
            WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config)
        };
        // Printing a web view needs a window; this one is never shown.
        // SAFETY: main thread; the window is released by its `Retained`, not
        // by `close`.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        window.setContentView(Some(&webview));
        let delegate = RenderDelegate::new(mtm, id);
        // SAFETY: main thread; the job keeps the delegate alive (the web
        // view only holds it weakly) until `Job::close` detaches it.
        unsafe { webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        JOBS.with_borrow_mut(|jobs| {
            jobs.insert(
                id,
                Job {
                    tx: tx.clone(),
                    page,
                    pdf,
                    window,
                    webview: webview.clone(),
                    _delegate: delegate,
                    document: None,
                    printing: false,
                },
            )
        });
        // SAFETY: main thread; no base URL, so the document is about:blank.
        let document = unsafe { webview.loadHTMLString_baseURL(&NSString::from_str(html), None) };
        JOBS.with_borrow_mut(|jobs| {
            if let Some(job) = jobs.get_mut(&id) {
                job.document = document;
            }
        });
        Ok(())
    }

    fn load_failed(id: u64, navigation: Option<&WKNavigation>, error: &NSError) {
        let document = JOBS.with_borrow(|jobs| {
            jobs.get(&id)
                .is_some_and(|job| !job.printing && job.is_document(navigation))
        });
        if document {
            finish(
                id,
                Err(render_failed(format!(
                    "the HTML failed to load: {}",
                    error.localizedDescription()
                ))),
            );
        }
    }

    fn start_printing(id: u64, navigation: Option<&WKNavigation>) {
        let ready = JOBS.with_borrow_mut(|jobs| {
            let job = jobs.get_mut(&id)?;
            if job.printing || !job.is_document(navigation) {
                return None;
            }
            job.printing = true;
            Some((
                print_operation(&job.webview, job.page, &job.pdf),
                job.window.clone(),
            ))
        });
        let Some((operation, window)) = ready else {
            return;
        };
        let operation = match operation {
            Ok(operation) => operation,
            Err(err) => return finish(id, Err(err)),
        };
        let delegate = Retained::into_raw(PrintDelegate::new(id));
        // AppKit prints on a thread of its own and then calls the delegate's
        // `printOperationDidRun:success:contextInfo:`; no job borrow is held
        // here in case it runs the operation before returning.
        // SAFETY: main thread; the delegate implements the selector with the
        // signature AppKit calls, and the leaked reference passed as context
        // keeps it alive until that call releases it.
        unsafe {
            operation.runOperationModalForWindow_delegate_didRunSelector_contextInfo(
                &window,
                Some(&*delegate.cast::<AnyObject>()),
                Some(sel!(printOperationDidRun:success:contextInfo:)),
                delegate.cast(),
            );
        }
    }

    /// Custom paper of the page size, zero margins, 100 % scale, no headers
    /// or footers, saved to `pdf` without panels.
    fn print_operation(
        webview: &WKWebView,
        page: HtmlPage,
        pdf: &Path,
    ) -> Result<Retained<NSPrintOperation>, AgentError> {
        let url = NSURL::from_file_path(pdf)
            .ok_or_else(|| render_failed("cannot address the PDF file"))?;
        let info = NSPrintInfo::new();
        info.setPaperSize(CGSize::new(
            mm_to_pt(page.width_mm),
            mm_to_pt(page.height_mm),
        ));
        info.setTopMargin(0.0);
        info.setBottomMargin(0.0);
        info.setLeftMargin(0.0);
        info.setRightMargin(0.0);
        info.setHorizontallyCentered(false);
        info.setVerticallyCentered(false);
        info.setScalingFactor(1.0);
        info.setHorizontalPagination(NSPrintingPaginationMode::Automatic);
        info.setVerticalPagination(NSPrintingPaginationMode::Automatic);
        // SAFETY: the AppKit constants are immutable statics; the dictionary
        // of an NSPrintInfo maps attribute names to objects.
        unsafe {
            info.setJobDisposition(NSPrintSaveJob);
            let attributes = info.dictionary();
            attributes.insert(NSPrintJobSavingURL, &*url);
            attributes.insert(NSPrintHeaderAndFooter, &*NSNumber::numberWithBool(false));
        }
        // SAFETY: main thread (called from a delegate callback).
        let operation = unsafe { webview.printOperationWithPrintInfo(&info) };
        operation.setShowsPrintPanel(false);
        operation.setShowsProgressPanel(false);
        // WebKit's print view starts with an empty frame and then prints
        // blank pages.
        if let Some(view) = operation.view() {
            view.setFrame(webview.frame());
        }
        Ok(operation)
    }

    /// Reports the outcome once and tears the job down.
    fn finish(id: u64, outcome: Outcome) {
        let Some(job) = JOBS.with_borrow_mut(|jobs| jobs.remove(&id)) else {
            return;
        };
        let _ = job.tx.send(outcome);
        // Closed after the callback that reported the outcome returns.
        let job = RefCell::new(Some(job));
        let close = RcBlock::new(move || {
            if let Some(job) = job.take() {
                job.close();
            }
        });
        // SAFETY: the main run loop runs the block on the main thread, where
        // the job's objects belong.
        unsafe { NSRunLoop::mainRunLoop().performBlock(&close) };
    }

    fn mm_to_px(mm: f32) -> f64 {
        (f64::from(mm) / 25.4 * 96.0).max(1.0)
    }

    fn mm_to_pt(mm: f32) -> f64 {
        f64::from(mm) / 25.4 * 72.0
    }
}

#[cfg(target_os = "linux")]
mod linux {
    // FFI wrappers are the only place unsafe code is allowed (see AGENTS.md).
    #![allow(unsafe_code)]

    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::mpsc::{self, Sender};
    use std::time::Duration;

    use gtk::glib;
    use gtk::prelude::*;
    use oneosx_print_agent::error::AgentError;
    use oneosx_print_agent::render::{CONTENT_SECURITY_POLICY, HtmlPage};
    use tauri::AppHandle;
    use webkit2gtk::{
        LoadEvent, NavigationPolicyDecision, NavigationPolicyDecisionExt, NetworkProxyMode,
        NetworkProxySettings, PermissionRequestExt, PolicyDecisionExt, PolicyDecisionType,
        PrintOperation, PrintOperationExt, Settings, SettingsExt, URIRequestExt, WebContext,
        WebView, WebViewExt, WebsiteDataManager, WebsiteDataManagerExt,
    };

    use super::output::{prepare, read_pdf};
    use super::render_failed;

    /// Every HTTP(S) and WebSocket request goes to this proxy, a closed
    /// local port (discard), so it fails even if the CSP were bypassed.
    const BLACKHOLE_PROXY: &str = "http://127.0.0.1:9";

    /// Main-thread outcome; the PDF itself is read by the waiting thread.
    type Outcome = Result<(), AgentError>;

    /// WebKitGTK only runs on the GTK main thread: the render is started
    /// there and this blocking thread waits for it, then reads the PDF.
    pub(super) fn render(
        app: &AppHandle,
        html: &str,
        page: HtmlPage,
        timeout: Duration,
    ) -> Result<Vec<u8>, AgentError> {
        let (html, temp) = prepare(html, page)?;
        let pdf = temp.pdf();
        let (tx, rx) = mpsc::channel();
        app.run_on_main_thread(move || {
            if let Err(err) = start(&html, page, &pdf, timeout, &tx) {
                let _ = tx.send(Err(err));
            }
        })
        .map_err(|err| render_failed(format!("cannot reach the main thread: {err}")))?;
        // The job's own timer reports a timeout first; this bound only
        // covers a main loop that never gets to the job.
        rx.recv_timeout(timeout.saturating_add(Duration::from_secs(2)))
            .map_err(|_| render_failed("HTML rendering timed out"))??;
        read_pdf(&temp.pdf())
    }

    /// One render in progress, owned by the GTK main thread. The job's timer
    /// holds the only strong reference; signal handlers hold weak ones, so
    /// late signals after the outcome do nothing.
    struct Job {
        tx: Sender<Outcome>,
        window: gtk::OffscreenWindow,
        webview: WebView,
        page: HtmlPage,
        pdf_uri: glib::GString,
        operation: Option<PrintOperation>,
        deadline: Option<glib::SourceId>,
    }

    type Slot = Rc<RefCell<Option<Job>>>;

    impl Job {
        fn close(self) {
            // Stops scripts that may still run (e.g. after a timeout).
            self.webview.terminate_web_process();
            // SAFETY: the window is a toplevel created for this job; neither
            // it nor the web view inside is used after this point (`self` is
            // consumed, signal handlers only hold weak job references).
            unsafe { self.window.destroy() };
        }
    }

    /// Starts one render on the GTK main thread. The outcome is sent to
    /// `tx` by the job's signal handlers or its timer.
    fn start(
        html: &str,
        page: HtmlPage,
        pdf: &Path,
        timeout: Duration,
        tx: &Sender<Outcome>,
    ) -> Result<(), AgentError> {
        let pdf_uri = glib::filename_to_uri(pdf, None)
            .map_err(|err| render_failed(format!("cannot address the PDF file: {err}")))?;
        let webview = sandboxed_webview();
        // Printing lays the document out on the paper size; the window only
        // gives the view a mapped, realistic viewport while it loads.
        let window = gtk::OffscreenWindow::new();
        window.set_default_size(mm_to_px(page.width_mm), mm_to_px(page.height_mm));
        window.add(&webview);
        window.show_all();

        let slot: Slot = Rc::new(RefCell::new(None));
        watch(&webview, &slot);
        let timer = Rc::clone(&slot);
        let deadline = glib::timeout_add_local_once(timeout, move || {
            if let Some(job) = timer.borrow_mut().as_mut() {
                // The source is already gone when its callback runs.
                job.deadline = None;
            }
            finish(&timer, Err(render_failed("HTML rendering timed out")));
        });
        *slot.borrow_mut() = Some(Job {
            tx: tx.clone(),
            window,
            webview: webview.clone(),
            page,
            pdf_uri,
            operation: None,
            deadline: Some(deadline),
        });
        webview.load_html(html, None);
        Ok(())
    }

    /// Reports the outcome once and tears the job down.
    fn finish(slot: &Slot, outcome: Outcome) {
        let Some(mut job) = slot.borrow_mut().take() else {
            return;
        };
        if let Some(deadline) = job.deadline.take() {
            deadline.remove();
        }
        let _ = job.tx.send(outcome);
        // Destroyed outside the signal emission that reported the outcome.
        glib::idle_add_local_once(move || job.close());
    }

    /// A web view with its own in-memory context: no Tauri URI schemes or
    /// IPC handlers, nothing shared with the UI or other renders, no network
    /// and no file access.
    fn sandboxed_webview() -> WebView {
        let data = WebsiteDataManager::new_ephemeral();
        let mut proxy = NetworkProxySettings::new(Some(BLACKHOLE_PROXY), &[]);
        data.set_network_proxy_settings(NetworkProxyMode::Custom, Some(&mut proxy));
        let context = WebContext::with_website_data_manager(&data);
        let settings = Settings::new();
        settings.set_javascript_can_open_windows_automatically(false);
        settings.set_javascript_can_access_clipboard(false);
        settings.set_enable_developer_extras(false);
        settings.set_allow_file_access_from_file_urls(false);
        settings.set_allow_universal_access_from_file_urls(false);
        settings.set_allow_top_navigation_to_data_urls(false);
        settings.set_enable_html5_local_storage(false);
        settings.set_enable_html5_database(false);
        settings.set_enable_webgl(false);
        settings.set_enable_webaudio(false);
        settings.set_enable_webrtc(false);
        settings.set_enable_media_stream(false);
        settings.set_print_backgrounds(true);
        WebView::builder()
            .web_context(&context)
            .settings(&settings)
            // Applies like an HTTP header, so markup cannot loosen it.
            .default_content_security_policy(CONTENT_SECURITY_POLICY)
            .build()
    }

    fn watch(webview: &WebView, slot: &Slot) {
        let weak = Rc::downgrade(slot);
        webview.connect_load_changed(move |webview, event| {
            if event == LoadEvent::Finished
                && let Some(slot) = weak.upgrade()
            {
                start_printing(&slot, webview);
            }
        });
        let weak = Rc::downgrade(slot);
        webview.connect_load_failed(move |_, _, uri, error| {
            // Blocked navigations away from the document fail too; only a
            // failure of the document itself ends the render.
            if is_document(uri)
                && let Some(slot) = weak.upgrade()
            {
                finish(
                    &slot,
                    Err(render_failed(format!("the HTML failed to load: {error}"))),
                );
            }
            // Handled: no error page.
            true
        });
        let weak = Rc::downgrade(slot);
        webview.connect_web_process_terminated(move |_, reason| {
            if let Some(slot) = weak.upgrade() {
                finish(
                    &slot,
                    Err(render_failed(format!(
                        "the WebKit web process stopped: {reason:?}"
                    ))),
                );
            }
        });
        // Only the document itself may load: links, forms, redirects and
        // frames could otherwise reach the network or the file system.
        webview.connect_decide_policy(|_, decision, kind| match kind {
            PolicyDecisionType::NavigationAction => {
                let allowed = decision
                    .downcast_ref::<NavigationPolicyDecision>()
                    .and_then(|decision| decision.navigation_action())
                    .and_then(|action| action.request())
                    .and_then(|request| request.uri())
                    .is_some_and(|uri| is_document(&uri));
                if allowed {
                    decision.use_();
                } else {
                    decision.ignore();
                }
                true
            }
            PolicyDecisionType::NewWindowAction => {
                decision.ignore();
                true
            }
            // Responses of allowed navigations: WebKit's default handling.
            _ => false,
        });
        // Nothing may open a window: `window.print()` would show the print
        // dialog, `alert`/`confirm`/`prompt` a message box.
        webview.connect_print(|_, _| true);
        webview.connect_script_dialog(|_, _| true);
        webview.connect_permission_request(|_, request| {
            request.deny();
            true
        });
    }

    /// `load_html` without a base URI loads the document as `about:blank`.
    fn is_document(uri: &str) -> bool {
        uri.is_empty()
            || uri
                .get(..6)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("about:"))
    }

    fn start_printing(slot: &Slot, webview: &WebView) {
        let operation = {
            let mut guard = slot.borrow_mut();
            let Some(job) = guard.as_mut() else {
                return;
            };
            if job.operation.is_some() {
                return;
            }
            let operation = print_operation(webview, job.page, &job.pdf_uri, slot);
            job.operation = Some(operation.clone());
            operation
        };
        // WebKit may run a nested main loop while it looks up the printer;
        // no borrow of the job may be held across it.
        operation.print();
    }

    /// Prints to `pdf_uri` through GTK's print-to-file printer: custom paper
    /// of the page size, zero margins, 100 % scale (WebKitGTK never adds
    /// headers or footers).
    fn print_operation(
        webview: &WebView,
        page: HtmlPage,
        pdf_uri: &str,
        slot: &Slot,
    ) -> PrintOperation {
        let settings = gtk::PrintSettings::new();
        settings.set_printer(&file_printer_name());
        // GTK_PRINT_SETTINGS_OUTPUT_FILE_FORMAT, GTK_PRINT_SETTINGS_OUTPUT_URI
        settings.set("output-file-format", Some("pdf"));
        settings.set("output-uri", Some(pdf_uri));
        settings.set_n_copies(1);
        settings.set_print_pages(gtk::PrintPages::All);
        settings.set_scale(100.0);

        let paper = gtk::PaperSize::new_custom(
            "oneosx-html",
            "oneosx-html",
            f64::from(page.width_mm),
            f64::from(page.height_mm),
            gtk::Unit::Mm,
        );
        let setup = gtk::PageSetup::new();
        // Portrait keeps the paper as given: a landscape page is a paper
        // wider than tall.
        setup.set_orientation(gtk::PageOrientation::Portrait);
        setup.set_paper_size(&paper);
        setup.set_top_margin(0.0, gtk::Unit::Mm);
        setup.set_bottom_margin(0.0, gtk::Unit::Mm);
        setup.set_left_margin(0.0, gtk::Unit::Mm);
        setup.set_right_margin(0.0, gtk::Unit::Mm);

        let operation = PrintOperation::new(webview);
        operation.set_print_settings(&settings);
        operation.set_page_setup(&setup);
        let weak = Rc::downgrade(slot);
        // `failed` is followed by `finished`, which then finds no job.
        operation.connect_failed(move |_, error| {
            if let Some(slot) = weak.upgrade() {
                finish(
                    &slot,
                    Err(render_failed(format!(
                        "WebKitGTK cannot print to PDF: {error}"
                    ))),
                );
            }
        });
        let weak = Rc::downgrade(slot);
        operation.connect_finished(move |_| {
            if let Some(slot) = weak.upgrade() {
                finish(&slot, Ok(()));
            }
        });
        operation
    }

    /// GTK names its print-to-file printer with a translated string and
    /// WebKit looks printers up by name, so the name is translated the same
    /// way GTK does it (gettext domain `gtk30`).
    fn file_printer_name() -> glib::GString {
        glib::dgettext(Some("gtk30"), "Print to File")
    }

    fn mm_to_px(mm: f32) -> i32 {
        // CSS pixels at 96 dpi, bounded so the offscreen surface stays small.
        (f64::from(mm) / 25.4 * 96.0).round().clamp(1.0, 4096.0) as i32
    }
}

/// Input and output of the macOS and Linux renderers.
#[cfg(unix)]
mod output {
    use std::os::unix::fs::DirBuilderExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use oneosx_print_agent::error::AgentError;
    use oneosx_print_agent::render::{HtmlPage, sandbox_html};

    use super::{render_failed, valid_page};

    /// The sandboxed HTML and a private directory for its PDF.
    pub(super) fn prepare(html: &str, page: HtmlPage) -> Result<(String, TempDir), AgentError> {
        valid_page(page)?;
        Ok((sandbox_html(html), TempDir::new()?))
    }

    pub(super) fn read_pdf(path: &Path) -> Result<Vec<u8>, AgentError> {
        let bytes = std::fs::read(path)
            .map_err(|err| render_failed(format!("cannot read the printed PDF: {err}")))?;
        if bytes.starts_with(b"%PDF") {
            Ok(bytes)
        } else {
            Err(render_failed("the web view did not produce a PDF"))
        }
    }

    /// Owner-only directory for the PDF of one render, removed with its
    /// contents when the render ends. It lives in the per-user runtime
    /// directory when there is one (Linux), else in the temp directory
    /// (per user on macOS).
    pub(super) struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Result<Self, AgentError> {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = dirs::runtime_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join(format!(
                    "oneosx-print-agent-render-{}-{id}",
                    std::process::id()
                ));
            // Fails if the path exists, so nobody else can own it.
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(|err| {
                    render_failed(format!("cannot create the render directory: {err}"))
                })?;
            Ok(Self(dir))
        }

        pub(super) fn pdf(&self) -> PathBuf {
            self.0.join("output.pdf")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

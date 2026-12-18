//! Real HTML to PDF renders through the shell's renderer and the platform
//! web view (WebView2, WKWebView, WebKitGTK), driven like the app does: a
//! Tauri app owns the main thread and a worker thread renders. WebKit needs
//! the process's main thread, which libtest does not give to tests, so this
//! test has no harness.
//!
//! Opt-in, as it needs a window server or display:
//! `ONEOSX_TEST_HTML_RENDER=1 cargo test -p oneosx-print-agent-desktop --test html_render`
//! (on Linux without a desktop, wrap it in `xvfb-run -a`).

// A test: clippy's `allow-unwrap-in-tests` only covers `#[test]` functions.
#![allow(clippy::unwrap_used, clippy::expect_used)]

// Only the renderer is used here; the module's own unit tests are not run
// without a harness.
#[allow(dead_code, unused_imports)]
#[path = "../src/render.rs"]
mod render;

use std::io::Read;
use std::net::TcpListener;
use std::panic::AssertUnwindSafe;
use std::time::Duration;

use oneosx_print_agent::model::Scale;
use oneosx_print_agent::raster::{RasterRequest, TargetPage, render_pages};
use oneosx_print_agent::render::{HtmlPage, HtmlRenderer as _};
use oneosx_print_agent::system::Document;
use tauri::AppHandle;

fn main() {
    if std::env::var_os("ONEOSX_TEST_HTML_RENDER").is_none() {
        println!("html_render: skipped (set ONEOSX_TEST_HTML_RENDER=1)");
        return;
    }
    let app = tauri::Builder::default()
        .build(tauri::generate_context!())
        .expect("cannot start the Tauri app");
    let handle = app.handle().clone();
    std::thread::spawn(move || {
        let passed = std::panic::catch_unwind(AssertUnwindSafe(|| {
            prints_paginated_pdf_without_network_or_dialogs(&handle);
        }))
        .is_ok();
        println!("html_render: {}", if passed { "ok" } else { "FAILED" });
        handle.exit(i32::from(!passed));
    });
    std::process::exit(app.run_return(|_, _| {}));
}

fn prints_paginated_pdf_without_network_or_dialogs(app: &AppHandle) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{port}");
    // Two 200 mm blocks on 150 mm pages, plus every way the document could
    // reach the network or open a window.
    let html = format!(
        r#"<!doctype html><html><head>
        <link rel="stylesheet" href="{url}/a.css">
        <style>body {{ margin: 0 }} div {{ height: 200mm; background: #000 }}</style>
        </head><body><img src="{url}/a.png"><div></div><div></div>
        <iframe src="{url}/frame"></iframe>
        <script>
          fetch("{url}/fetch").catch(() => {{}});
          alert("x");
          window.print();
          window.open("{url}/popup");
          location.href = "{url}/redirect";
        </script></body></html>"#
    );
    let page = HtmlPage {
        width_mm: 100.0,
        height_mm: 150.0,
    };
    let pdf = render::HtmlRenderer::new(app)
        .render(&html, page, Duration::from_secs(30))
        .unwrap();

    if let Ok((mut stream, _)) = listener.accept() {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let mut buffer = [0u8; 512];
        let read = stream.read(&mut buffer).unwrap_or(0);
        panic!(
            "the render reached the network: {}",
            String::from_utf8_lossy(&buffer[..read])
        );
    }
    // Rasterized at 10 px/mm onto a continuous 100 mm roll, every page is
    // 1500 px tall: at actual size that is its height, fitted to the roll
    // width it is its aspect ratio.
    let document = Document::Pdf(pdf);
    for scale in [Scale::Actual, Scale::Fit] {
        let request = RasterRequest {
            dpi_x: 254,
            dpi_y: 254,
            page: TargetPage {
                width_mm: 100.0,
                height_mm: None,
            },
            orientation: None,
            scale,
            pages: None,
            color: false,
        };
        let mut heights = Vec::new();
        render_pages(&document, &request, &mut |raster| {
            heights.push(raster.height);
            Ok(())
        })
        .unwrap();
        assert!(heights.len() >= 3, "{scale:?} pages: {heights:?}");
        assert!(
            heights.iter().all(|height| height.abs_diff(1500) <= 2),
            "{scale:?}: {heights:?}"
        );
    }
}

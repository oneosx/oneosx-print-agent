//! macOS-only shell integration.
//!
//! A bare executable (not an `.app` bundle) has no bundled `.icns`, so the
//! Dock would show the generic "exec" icon. Tauri only sets the icon in
//! development builds; we set it in every build.

// FFI wrappers are the only place unsafe code is allowed (see AGENTS.md).
#![allow(unsafe_code)]

use objc2::{AllocAnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage};
use objc2_foundation::NSData;

/// Rounded-plate icon following the macOS icon grid (`icons/icon-macos.svg`).
const DOCK_ICON: &[u8] = include_bytes!("../icons/dock-macos.png");

/// Sets the Dock icon. Must run on the main thread (Tauri's `setup` does).
pub fn set_dock_icon() {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!("dock icon not set: not on the main thread");
        return;
    };
    let data = NSData::with_bytes(DOCK_ICON);
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
        tracing::warn!("dock icon not set: image data is invalid");
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: called on the main thread (checked above) with a valid image.
    unsafe { app.setApplicationIconImage(Some(&image)) };
}

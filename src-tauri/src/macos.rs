//! macOS-only shell integration.
//!
//! The agent lives in the menu bar: it shows a Dock icon only while its
//! window is open, like other menu-bar utilities.
//!
//! A bare executable (not an `.app` bundle) has no bundled `.icns`, so the
//! Dock would show the generic "exec" icon. Tauri only sets the icon in
//! development builds; we set it in every build, each time the icon appears.

// FFI wrappers are the only place unsafe code is allowed (see AGENTS.md).
#![allow(unsafe_code)]

use objc2::{AllocAnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage};
use objc2_foundation::NSData;
use tauri::{ActivationPolicy, AppHandle};

/// Rounded-plate icon following the macOS icon grid (`icons/icon-macos.svg`).
const DOCK_ICON: &[u8] = include_bytes!("../icons/dock-macos.png");

/// Shows or hides the Dock icon (and the app menu). The window itself is
/// shown or hidden by the caller.
pub fn show_in_dock(app: &AppHandle, visible: bool) {
    let policy = if visible {
        ActivationPolicy::Regular
    } else {
        ActivationPolicy::Accessory
    };
    if let Err(err) = app.set_activation_policy(policy) {
        tracing::warn!(error = %err, "cannot change the Dock visibility");
        return;
    }
    if visible {
        // Queued after the policy change on the main thread, so the icon is
        // set once the Dock tile exists.
        if let Err(err) = app.run_on_main_thread(set_dock_icon) {
            tracing::warn!(error = %err, "cannot set the dock icon");
        }
    }
}

/// Sets the Dock icon. Must run on the main thread.
fn set_dock_icon() {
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

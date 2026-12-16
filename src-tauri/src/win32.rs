//! Win32 calls the shell needs: the WebView2 Runtime check (without it the
//! window cannot open, and a windowless release build would otherwise exit
//! silently), native error boxes, and the taskbar theme for the tray glyph.

// FFI wrappers are the only place unsafe code is allowed (see AGENTS.md).
#![allow(unsafe_code)]

use webview2_com::Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString;
use webview2_com::take_pwstr;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

/// Whether the taskbar uses the light theme. Missing value (Windows 10
/// before 1903) means the classic dark taskbar.
pub fn taskbar_is_light() -> bool {
    let mut value: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: the key and value names are static NUL-terminated literals,
    // `value` is a writable u32 and `size` holds its exact byte length.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&raw mut size),
        )
    };
    status.is_ok() && value != 0
}

pub fn runtime_installed() -> bool {
    let mut version = PWSTR::null();
    // SAFETY: a null folder asks for the installed Evergreen runtime, and
    // `version` is a valid out-pointer for the duration of the call.
    let result =
        unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version) };
    if version.is_null() {
        if let Err(err) = result {
            tracing::warn!(error = %err, "WebView2 Runtime not found");
        }
        return false;
    }
    // Frees the CoTaskMem buffer the call allocated.
    let version = take_pwstr(version);
    tracing::info!(%version, "WebView2 Runtime found");
    result.is_ok()
}

/// Native error box, for failures that happen before or instead of the
/// window.
pub fn show_error(title: &str, body: &str) {
    let body = HSTRING::from(body);
    let title = HSTRING::from(title);
    // SAFETY: both strings are NUL-terminated HSTRINGs that outlive the call;
    // no owner window exists yet.
    unsafe {
        MessageBoxW(None, &body, &title, MB_OK | MB_ICONERROR);
    }
}

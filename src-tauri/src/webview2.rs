//! Detects the WebView2 Runtime before the window is created. Without it the
//! window cannot open, and a windowless release build would otherwise exit
//! without telling the user why.

// FFI wrappers are the only place unsafe code is allowed (see AGENTS.md).
#![allow(unsafe_code)]

use webview2_com::Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString;
use webview2_com::take_pwstr;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{HSTRING, PCWSTR, PWSTR};

use crate::i18n::{Lang, Text};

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

pub fn show_missing_dialog(lang: Lang) {
    let body = HSTRING::from(lang.text(Text::WebView2MissingBody));
    let title = HSTRING::from(lang.text(Text::WebView2MissingTitle));
    // SAFETY: both strings are NUL-terminated HSTRINGs that outlive the call;
    // no owner window exists yet.
    unsafe {
        MessageBoxW(None, &body, &title, MB_OK | MB_ICONERROR);
    }
}

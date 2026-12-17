//! System tray icon. It is the only place that offers quitting, because
//! closing the window keeps the agent running.

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Result, Wry};

use crate::i18n::{Lang, Text};

const TRAY_ID: &str = "main";
const MENU_SHOW: &str = "show";
const MENU_QUIT: &str = "quit";

/// The tray shows a monochrome printer glyph without a background, like the
/// system's own status icons (source: `icons/tray.svg`, rendered with
/// padding so it matches the visual size of neighbouring icons).
/// macOS tints the black template image for the menu bar itself; 36 px is
/// 18 pt at 2x, the menu bar icon height.
#[cfg(target_os = "macos")]
fn glyph() -> Result<(Image<'static>, bool)> {
    Ok((
        Image::from_bytes(include_bytes!("../icons/tray-macos.png"))?,
        true,
    ))
}

/// Windows and Linux do not tint tray icons, so pick the glyph that contrasts
/// with the taskbar.
#[cfg(not(target_os = "macos"))]
fn glyph() -> Result<(Image<'static>, bool)> {
    #[cfg(windows)]
    let light_taskbar = crate::win32::taskbar_is_light();
    // Linux panels are dark by default in GNOME and KDE.
    #[cfg(not(windows))]
    let light_taskbar = false;
    let bytes: &'static [u8] = if light_taskbar {
        include_bytes!("../icons/tray-black-32.png")
    } else {
        include_bytes!("../icons/tray-white-32.png")
    };
    Ok((Image::from_bytes(bytes)?, false))
}

/// Re-picks the glyph after the system theme changed.
pub fn refresh_glyph(app: &AppHandle) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    let result = glyph().and_then(|(icon, template)| {
        if template {
            tray.set_icon_templated(Some(icon))
        } else {
            tray.set_icon(Some(icon))
        }
    });
    if let Err(err) = result {
        tracing::warn!(error = %err, "cannot update tray icon");
    }
}

/// Menu items whose text follows the language setting.
struct TrayMenu {
    show: MenuItem<Wry>,
    quit: MenuItem<Wry>,
}

/// Switches the tray texts to `lang`.
pub fn set_language(app: &AppHandle, lang: Lang) {
    let Some(menu) = app.try_state::<TrayMenu>() else {
        return;
    };
    let result = menu
        .show
        .set_text(lang.text(Text::ShowWindow))
        .and_then(|()| menu.quit.set_text(lang.text(Text::Quit)))
        .and_then(|()| match app.tray_by_id(TRAY_ID) {
            Some(tray) => tray.set_tooltip(Some(lang.text(Text::AppName))),
            None => Ok(()),
        });
    if let Err(err) = result {
        tracing::warn!(error = %err, "cannot update tray texts");
    }
}

pub fn create(app: &AppHandle, lang: Lang) -> Result<()> {
    let show = MenuItem::with_id(
        app,
        MENU_SHOW,
        lang.text(Text::ShowWindow),
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, MENU_QUIT, lang.text(Text::Quit), true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;

    let (icon, template) = glyph()?;
    let builder = TrayIconBuilder::with_id(TRAY_ID);
    let builder = if template {
        builder.icon_templated(icon)
    } else {
        builder.icon(icon)
    };
    builder
        .tooltip(lang.text(Text::AppName))
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            MENU_SHOW => crate::show_main_window(app),
            MENU_QUIT => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                crate::show_main_window(tray.app_handle());
            }
        })
        .build(app)?;
    app.manage(TrayMenu { show, quit });
    Ok(())
}

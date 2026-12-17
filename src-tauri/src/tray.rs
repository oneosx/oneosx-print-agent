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
    #[cfg(target_os = "linux")]
    let light_taskbar = linux_panel::is_light();
    let bytes: &'static [u8] = if light_taskbar {
        include_bytes!("../icons/tray-black-32.png")
    } else {
        include_bytes!("../icons/tray-white-32.png")
    };
    Ok((Image::from_bytes(bytes)?, false))
}

/// Which glyph contrasts with the Linux panel that shows the tray
/// (AppIndicator / StatusNotifierItem). GNOME Shell, Cinnamon, Budgie,
/// Pantheon and most other desktops draw a dark panel in light and dark
/// mode; KDE Plasma's panel follows the Plasma style.
#[cfg(any(target_os = "linux", test))]
mod linux_panel {
    #[cfg(target_os = "linux")]
    pub fn is_light() -> bool {
        let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktops| {
            desktops
                .split(':')
                .any(|name| name.eq_ignore_ascii_case("KDE"))
        });
        if !kde {
            return false;
        }
        let Some(config) = dirs::config_dir() else {
            return false;
        };
        let read = |name: &str| std::fs::read_to_string(config.join(name)).unwrap_or_default();
        plasma_panel_is_light(&read("plasmarc"), &read("kdeglobals"))
    }

    /// Plasma styles such as Breeze Dark and Breeze Light fix the panel
    /// colors (Breeze Twilight uses Breeze Dark's); the default Breeze style
    /// follows the color scheme's window background, Breeze Light when
    /// nothing is configured.
    pub(super) fn plasma_panel_is_light(plasmarc: &str, kdeglobals: &str) -> bool {
        let style = ini_value(plasmarc, "Theme", "name")
            .unwrap_or("default")
            .to_ascii_lowercase();
        if style.contains("dark") {
            return false;
        }
        if style.contains("light") {
            return true;
        }
        ini_value(kdeglobals, "Colors:Window", "BackgroundNormal")
            .and_then(luminance)
            .is_none_or(|luminance| luminance > 0.5)
    }

    /// The first `key=value` in `[section]` of a KDE config file.
    fn ini_value<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
        let mut in_section = false;
        for line in text.lines().map(str::trim) {
            if let Some(name) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            {
                in_section = name == section;
            } else if in_section
                && let Some((name, value)) = line.split_once('=')
                && name.trim() == key
            {
                return Some(value.trim());
            }
        }
        None
    }

    /// Relative luminance (0–1) of a KDE `r,g,b` color.
    fn luminance(rgb: &str) -> Option<f32> {
        let mut channels = rgb
            .split(',')
            .map(|channel| channel.trim().parse::<u8>().ok());
        let (Some(Some(r)), Some(Some(g)), Some(Some(b)), None) = (
            channels.next(),
            channels.next(),
            channels.next(),
            channels.next(),
        ) else {
            return None;
        };
        Some((0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)) / 255.0)
    }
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
            MENU_QUIT => {
                // Withdraws shared printers from the LAN (at most ~1 s).
                if let Some(agent) = app.try_state::<oneosx_print_agent::Agent>() {
                    agent.shutdown();
                }
                app.exit(0);
            }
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

#[cfg(test)]
mod tests {
    use super::linux_panel::plasma_panel_is_light;

    const BREEZE_LIGHT_COLORS: &str = "[General]\nColorScheme=BreezeLight\n\n[Colors:View]\nBackgroundNormal=255,255,255\n\n[Colors:Window]\nBackgroundAlternate=227,229,231\nBackgroundNormal=239,240,241\n";
    const BREEZE_DARK_COLORS: &str =
        "[Colors:Window]\nBackgroundNormal=32,35,38\n[WM]\nactiveBackground=39,44,49\n";

    #[test]
    fn default_plasma_style_follows_the_color_scheme() {
        assert!(plasma_panel_is_light("", BREEZE_LIGHT_COLORS));
        assert!(!plasma_panel_is_light(
            "[Theme]\nname=default\n",
            BREEZE_DARK_COLORS
        ));
        // Fresh profile: Breeze Light.
        assert!(plasma_panel_is_light("", ""));
    }

    #[test]
    fn named_plasma_styles_override_the_color_scheme() {
        // Breeze Twilight: light windows, dark panel.
        assert!(!plasma_panel_is_light(
            "[Theme]\nname=breeze-dark\n",
            BREEZE_LIGHT_COLORS
        ));
        assert!(plasma_panel_is_light(
            "[Theme]\nname=breeze-light\n",
            BREEZE_DARK_COLORS
        ));
    }

    #[test]
    fn keys_of_other_sections_and_malformed_colors_are_ignored() {
        let plasmarc = "[Wallpapers]\nname=dark-forest\n[Theme]\nname = default\n";
        assert!(plasma_panel_is_light(plasmarc, BREEZE_LIGHT_COLORS));
        assert!(plasma_panel_is_light(
            "",
            "[Colors:Window]\nBackgroundNormal=32,35\n"
        ));
        assert!(plasma_panel_is_light(
            "",
            "[Colors:Window]\nBackgroundNormal=32,35,38,4\n"
        ));
        assert!(!plasma_panel_is_light(
            "",
            "[Colors:Window]\nBackgroundNormal = 32, 35, 38\n"
        ));
    }
}

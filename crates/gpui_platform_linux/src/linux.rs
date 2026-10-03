#[cfg(any(feature = "wayland", feature = "x11"))]
mod clipboard_formats;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod clipboard_transfer;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod compose;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod desktop_window_settings;
mod dispatcher;
mod display_connection;
mod headless;
mod keyboard;
mod platform;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod power;
mod system_notifications;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod text_system;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod titlebar_action;
#[cfg(feature = "wayland")]
mod wayland;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod window_frame;
#[cfg(feature = "x11")]
mod x11;

#[cfg(any(feature = "wayland", feature = "x11"))]
mod xdg_desktop_portal;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod xkb_facts;

pub(crate) use dispatcher::*;
pub(crate) use display_connection::{Backend, DisplayConnection, select_backend};
pub(crate) use headless::*;
pub(crate) use keyboard::*;
pub(crate) use platform::*;
#[cfg(any(feature = "wayland", feature = "x11"))]
pub(crate) use text_system::*;
#[cfg(any(feature = "wayland", feature = "x11"))]
pub(crate) use titlebar_action::*;
#[cfg(feature = "wayland")]
pub(crate) use wayland::*;
#[cfg(feature = "x11")]
pub(crate) use x11::*;

use std::rc::Rc;

use gpui::WindowingModes;

/// Returns the default platform implementation for the current OS.
///
/// A windowed platform connects to the display server the process environment names, or starts
/// headless when it names none, and can switch between those modes later. A headless platform
/// stays headless.
pub fn current_platform(headless: bool) -> Rc<dyn gpui::Platform> {
    if headless || std::env::var_os("GPUI_HEADLESS").is_some() {
        linux_platform(WindowingModes::HEADLESS)
    } else {
        linux_platform(WindowingModes::all())
    }
}

/// Returns a platform that may switch among `allowed_modes`.
///
/// It starts windowed in the process's own environment, or headless if that names no allowed
/// display server. Set another initial mode with [`gpui::Application::with_windowing`].
pub fn linux_platform(allowed_modes: WindowingModes) -> Rc<dyn gpui::Platform> {
    Rc::new(LinuxPlatform::new(allowed_modes))
}

/// The desktop fallback is available even when the settings portal has no provider.
pub(crate) fn desktop_button_layout() -> gpui::WindowButtonLayout {
    let desktops = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if desktops
        .split(':')
        .any(|desktop| desktop.eq_ignore_ascii_case("GNOME"))
    {
        gpui::WindowButtonLayout {
            left: [None; 3],
            right: [Some(gpui::WindowButton::Close), None, None],
        }
    } else {
        gpui::WindowButtonLayout::linux_default()
    }
}

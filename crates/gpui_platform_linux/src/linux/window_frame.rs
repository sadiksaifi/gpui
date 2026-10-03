use gpui::{Bounds, Pixels, WindowBounds, WindowDecorations, px};

/// Converts visible content bounds to surface bounds only when the native window uses a
/// transparent client frame. Minimum sizes stay in visible content coordinates.
pub(crate) fn client_frame_bounds(
    bounds: Bounds<Pixels>,
    decorations: WindowDecorations,
    requested_inset: Pixels,
    transparent_frame_supported: bool,
) -> (Bounds<Pixels>, Pixels) {
    let inset = if decorations == WindowDecorations::Client && transparent_frame_supported {
        requested_inset.max(px(0.0))
    } else {
        px(0.0)
    };
    (bounds.dilate(inset), inset)
}

/// Applies [`client_frame_bounds`] to the bounds of a window that may open maximized or
/// fullscreen, whose bounds are its restore bounds in visible content coordinates.
pub(crate) fn client_frame_window_bounds(
    window_bounds: WindowBounds,
    decorations: WindowDecorations,
    requested_inset: Pixels,
    transparent_frame_supported: bool,
) -> (WindowBounds, Pixels) {
    let (bounds, inset) = client_frame_bounds(
        window_bounds.get_bounds(),
        decorations,
        requested_inset,
        transparent_frame_supported,
    );
    let window_bounds = match window_bounds {
        WindowBounds::Windowed(_) => WindowBounds::Windowed(bounds),
        WindowBounds::Maximized(_) => WindowBounds::Maximized(bounds),
        WindowBounds::Fullscreen(_) => WindowBounds::Fullscreen(bounds),
    };
    (window_bounds, inset)
}

/// Inverts [`client_frame_window_bounds`] for a window whose surface holds a shadow gutter
/// `inset` wide, so that bounds saved from a window reopen it with the same visible content.
#[cfg(feature = "wayland")]
pub(crate) fn content_window_bounds(window_bounds: WindowBounds, inset: Pixels) -> WindowBounds {
    match window_bounds {
        WindowBounds::Windowed(bounds) => WindowBounds::Windowed(bounds.inset(inset)),
        WindowBounds::Maximized(bounds) => WindowBounds::Maximized(bounds.inset(inset)),
        WindowBounds::Fullscreen(bounds) => WindowBounds::Fullscreen(bounds.inset(inset)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[cfg(feature = "wayland")]
    #[test]
    fn saved_bounds_reopen_every_window_state_with_the_same_content() {
        let content = Bounds::new(point(px(100.), px(200.)), size(px(900.), px(580.)));
        for saved in [
            WindowBounds::Windowed(content),
            WindowBounds::Maximized(content),
            WindowBounds::Fullscreen(content),
        ] {
            let (surface, inset) =
                client_frame_window_bounds(saved, WindowDecorations::Client, px(24.), true);
            assert_eq!(content_window_bounds(surface, inset), saved);
        }
    }

    #[test]
    fn client_frame_preserves_initial_visible_content_and_center() {
        let content = Bounds::new(point(px(100.), px(200.)), size(px(900.), px(580.)));
        let (surface, inset) =
            client_frame_bounds(content, WindowDecorations::Client, px(24.), true);
        assert_eq!(surface.origin, point(px(76.), px(176.)));
        assert_eq!(surface.size, size(px(948.), px(628.)));
        assert_eq!(surface.inset(inset), content);
    }

    #[test]
    fn opaque_client_and_server_frames_reserve_no_shadow_gutter() {
        let content = Bounds::new(point(px(100.), px(200.)), size(px(900.), px(580.)));
        for (decorations, supported) in [
            (WindowDecorations::Client, false),
            (WindowDecorations::Server, true),
        ] {
            let (surface, inset) = client_frame_bounds(content, decorations, px(24.), supported);
            assert_eq!(surface, content);
            assert_eq!(inset, px(0.));
        }
    }

    #[test]
    fn client_frame_keeps_the_requested_window_state() {
        let content = Bounds::new(point(px(100.), px(200.)), size(px(900.), px(580.)));
        let (window_bounds, inset) = client_frame_window_bounds(
            WindowBounds::Maximized(content),
            WindowDecorations::Client,
            px(24.),
            true,
        );
        assert_eq!(inset, px(24.));
        assert_eq!(
            window_bounds,
            WindowBounds::Maximized(content.dilate(px(24.)))
        );
    }
}

/// An explicit client decoration request remains authoritative across protocol configure events.
#[cfg(feature = "wayland")]
pub(crate) fn configured_decorations(
    requested: WindowDecorations,
    configured: WindowDecorations,
) -> WindowDecorations {
    if requested == WindowDecorations::Client {
        WindowDecorations::Client
    } else {
        configured
    }
}

#[cfg(all(test, feature = "wayland"))]
#[test]
fn explicit_client_decorations_never_accept_server_mode() {
    assert_eq!(
        configured_decorations(WindowDecorations::Client, WindowDecorations::Server),
        WindowDecorations::Client
    );
    assert_eq!(
        configured_decorations(WindowDecorations::Client, WindowDecorations::Client),
        WindowDecorations::Client
    );
    assert_eq!(
        configured_decorations(WindowDecorations::Server, WindowDecorations::Server),
        WindowDecorations::Server
    );
}

//! Native regression fixture for the macOS Fill title bar action.
//! Set "Double-click a window's title bar" to Fill, then run with
//! `cargo run -p gpui_platform --example macos_titlebar_double_click`.
//! Run once with tiling margins enabled and once with them disabled.

#[cfg(target_os = "macos")]
fn main() {
    native::main();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("the title bar fixture requires macOS");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
mod native {
    use anyhow::{Result, anyhow, bail, ensure};
    use gpui::{
        AsyncApp, Bounds, Context, Pixels, Render, Window, WindowBounds, WindowHandle,
        WindowOptions, div, prelude::*, px, size,
    };
    use objc2::{
        class, msg_send,
        runtime::{AnyObject, Bool, Sel},
        sel,
    };
    use objc2_foundation::NSString;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::time::Duration;

    fn fill_selected() -> bool {
        // SAFETY: Every message is a standard Foundation method on live objects, and a nil
        // receiver answers nil or NO.
        unsafe {
            let defaults: *mut AnyObject = msg_send![class!(NSUserDefaults), standardUserDefaults];
            let domain = NSString::from_str("NSGlobalDomain");
            let key = NSString::from_str("AppleActionOnDoubleClick");
            let fill = NSString::from_str("Fill");
            let domain: *mut AnyObject = msg_send![defaults, persistentDomainForName: &*domain];
            let action: *mut AnyObject = msg_send![domain, objectForKey: &*key];
            let selected: Bool = msg_send![action, isEqualToString: &*fill];
            selected.as_bool()
        }
    }

    fn native_tile(window: &Window, action: Sel) -> Result<()> {
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|error| anyhow!("native window handle: {error:?}"))?;
        let RawWindowHandle::AppKit(native) = handle.as_raw() else {
            bail!("expected an AppKit window");
        };
        // SAFETY: The view and its window remain live on the foreground thread.
        unsafe {
            let view = native.ns_view.as_ptr() as *mut AnyObject;
            let native_window: *mut AnyObject = msg_send![view, window];
            let supported: Bool = msg_send![native_window, respondsToSelector: action];
            ensure!(supported.as_bool(), "native tiling action is unavailable");
            let _: *mut AnyObject = msg_send![
                native_window,
                performSelector: action,
                withObject: std::ptr::null_mut::<AnyObject>()
            ];
        }
        Ok(())
    }

    struct Fixture;

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    fn close(a: Bounds<Pixels>, b: Bounds<Pixels>) -> bool {
        // AppKit's native untile action can round an edge by one point.
        (a.origin.x - b.origin.x).abs() <= px(1.)
            && (a.origin.y - b.origin.y).abs() <= px(1.)
            && (a.size.width - b.size.width).abs() <= px(1.)
            && (a.size.height - b.size.height).abs() <= px(1.)
    }

    fn same_size(a: Bounds<Pixels>, b: Bounds<Pixels>) -> bool {
        (a.size.width - b.size.width).abs() <= px(1.)
            && (a.size.height - b.size.height).abs() <= px(1.)
    }

    async fn settle(cx: &AsyncApp) {
        cx.background_executor().timer(Duration::from_secs(1)).await;
    }

    async fn run(handle: WindowHandle<Fixture>, cx: &mut AsyncApp) -> Result<()> {
        let bounds = |cx: &mut AsyncApp| handle.update(cx, |_, window, _| window.bounds());
        let double_click =
            |cx: &mut AsyncApp| handle.update(cx, |_, window, _| window.titlebar_double_click());
        settle(cx).await;
        for cycle in 0..2 {
            let original = bounds(cx)?;
            double_click(cx)?;
            settle(cx).await;
            let filled = bounds(cx)?;
            ensure!(
                filled.size.width > original.size.width
                    && filled.size.height > original.size.height,
                "cycle {cycle}: first double-click did not fill: {original:?} -> {filled:?}"
            );
            double_click(cx)?;
            settle(cx).await;
            let restored = bounds(cx)?;
            ensure!(
                close(restored, original),
                "cycle {cycle}: second double-click did not restore: {original:?} -> {restored:?}"
            );
            println!("cycle {cycle}: {original:?} -> {filled:?} -> {restored:?}");
        }

        let original = bounds(cx)?;
        handle.update(cx, |_, window, _| native_tile(window, sel!(_zoomFill:)))??;
        settle(cx).await;
        let filled_reference = bounds(cx)?;
        double_click(cx)?;
        settle(cx).await;
        let restored = bounds(cx)?;
        ensure!(
            same_size(restored, original),
            "externally filled window did not restore: {original:?} -> {restored:?}"
        );

        for action in [sel!(_zoomLeft:), sel!(_zoomTop:), sel!(_zoomTopLeft:)] {
            let original = bounds(cx)?;
            handle.update(cx, |_, window, _| native_tile(window, action))??;
            settle(cx).await;
            let tiled = bounds(cx)?;
            ensure!(
                tiled.size.width < filled_reference.size.width
                    || tiled.size.height < filled_reference.size.height,
                "native action did not tile: {tiled:?}"
            );
            double_click(cx)?;
            settle(cx).await;
            let filled = bounds(cx)?;
            ensure!(
                same_size(filled, filled_reference),
                "tiled window did not fill: {tiled:?} -> {filled:?}"
            );
            double_click(cx)?;
            settle(cx).await;
            let restored = bounds(cx)?;
            ensure!(
                close(restored, original),
                "tile/Fill did not restore: {original:?} -> {restored:?}"
            );
            println!("tile: {tiled:?} -> {filled:?} -> {restored:?}");
        }
        Ok(())
    }

    pub(super) fn main() {
        if !fill_selected() {
            eprintln!(
                "set the macOS title bar double-click action to Fill before running this fixture"
            );
            std::process::exit(1);
        }
        gpui_platform::application().run(|cx| {
            let bounds = Bounds::centered(None, size(px(700.), px(450.)), cx);
            let opening = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| cx.new(|_| Fixture),
            );
            cx.activate(true);
            cx.spawn(async move |cx| {
                let result = match opening.await {
                    Ok(handle) => run(handle, cx).await,
                    Err(error) => Err(error),
                };
                if let Err(error) = result {
                    eprintln!("titlebar_double_click status=fail reason={error:#}");
                    // AppKit's terminate: exits with status 0, so fail before quitting.
                    std::process::exit(1);
                }
                println!("titlebar_double_click status=pass");
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }
}

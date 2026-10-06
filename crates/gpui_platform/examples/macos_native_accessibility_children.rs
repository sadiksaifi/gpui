//! Native fixture for platform accessibility objects attached to GPUI nodes. AppKit must
//! reach an attached object through the window's accessibility tree, and lose it once the
//! element stops attaching it.
//!
//! Run with `cargo run -p gpui_platform --example macos_native_accessibility_children`.

#[cfg(target_os = "macos")]
fn main() {
    native::main();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("the native accessibility children fixture requires macOS");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
mod native {
    use anyhow::{Context as _, Result, anyhow, ensure};
    use gpui::{
        AsyncApp, Context, NativeAccessibilityElement, Render, Window, WindowHandle, WindowOptions,
        div, prelude::*, px,
    };
    use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
    use objc2_foundation::NSString;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::{ptr::NonNull, rc::Rc, time::Duration};

    struct Fixture {
        element: NativeAccessibilityElement,
        attached: bool,
    }

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let element = self.attached.then(|| self.element.clone());
            div().size_full().child(
                div()
                    .id("pane")
                    .role(gpui::Role::Group)
                    .aria_label("Pane")
                    .size(px(100.))
                    .a11y_synthetic_children(move |builder| {
                        builder.attach_native_children(element);
                    }),
            )
        }
    }

    fn content_view(window: WindowHandle<Fixture>, cx: &mut AsyncApp) -> Result<*mut AnyObject> {
        let view = window
            .update(cx, |_, window, _| {
                match HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) {
                    Ok(RawWindowHandle::AppKit(handle)) => {
                        Some(handle.ns_view.as_ptr() as *mut AnyObject)
                    }
                    _ => None,
                }
            })
            .map_err(|_| anyhow!("window unavailable"))?
            .context("native view unavailable")?;
        // SAFETY: `view` is the window's live GPUIView on the main thread.
        Ok(unsafe {
            let native_window: *mut AnyObject = msg_send![view, window];
            msg_send![native_window, contentView]
        })
    }

    /// Whether `target` is reachable through `accessibilityChildren` from `root`.
    fn reaches(root: *mut AnyObject, target: *mut AnyObject, depth: usize) -> bool {
        if root == target {
            return true;
        }
        if depth == 0 || root.is_null() {
            return false;
        }
        // SAFETY: AppKit returns live accessibility objects on the main thread.
        unsafe {
            let children: *mut AnyObject = msg_send![root, accessibilityChildren];
            if children.is_null() {
                return false;
            }
            let count: usize = msg_send![children, count];
            (0..count).any(|index| {
                let child: *mut AnyObject = msg_send![children, objectAtIndex: index];
                reaches(child, target, depth - 1)
            })
        }
    }

    async fn settle(cx: &AsyncApp) {
        cx.background_executor()
            .timer(Duration::from_millis(300))
            .await;
    }

    async fn run(
        window: WindowHandle<Fixture>,
        target: *mut AnyObject,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        settle(cx).await;
        let root = content_view(window, cx)?;
        // The first query activates accessibility; the next frame publishes the tree.
        reaches(root, target, 16);
        window
            .update(cx, |_, window, _| window.refresh())
            .map_err(|_| anyhow!("window unavailable"))?;
        settle(cx).await;
        ensure!(
            reaches(root, target, 16),
            "the attached native element is not in the accessibility tree"
        );

        window
            .update(cx, |view, _, cx| {
                view.attached = false;
                cx.notify();
            })
            .map_err(|_| anyhow!("window unavailable"))?;
        settle(cx).await;
        ensure!(
            !reaches(root, target, 16),
            "the native element outlived the frame that attached it"
        );
        Ok(())
    }

    pub(super) fn main() {
        gpui_platform::application().run(|cx| {
            // SAFETY: Main-thread Foundation and AppKit calls on objects this fixture owns.
            let object: Retained<AnyObject> = unsafe {
                let object: *mut AnyObject = msg_send![class!(NSAccessibilityElement), new];
                let label = NSString::from_str("Native");
                let _: () = msg_send![object, setAccessibilityLabel: &*label];
                Retained::from_raw(object).expect("native accessibility element")
            };
            let target = Retained::as_ptr(&object).cast_mut();
            let pointer = NonNull::new(target.cast()).expect("non-null element");
            // SAFETY: `object` is a live NSAccessibilityElement kept alive by the owner and
            // used only on the main thread.
            let element = unsafe { NativeAccessibilityElement::new(pointer, Rc::new(object)) };
            let opening = cx.open_window(WindowOptions::default(), |_, cx| {
                cx.new(|_| Fixture {
                    element,
                    attached: true,
                })
            });
            cx.activate(true);
            cx.spawn(async move |cx| {
                let result = match opening.await {
                    Ok(window) => run(window, target, cx).await,
                    Err(error) => Err(error),
                };
                if let Err(error) = result {
                    eprintln!("native_accessibility_children status=fail reason={error:#}");
                    // AppKit's terminate: exits with status 0, so fail before quitting.
                    std::process::exit(1);
                }
                println!("native_accessibility_children status=pass");
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }
}

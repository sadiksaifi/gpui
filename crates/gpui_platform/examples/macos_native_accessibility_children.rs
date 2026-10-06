//! Native fixture for platform accessibility objects attached to GPUI nodes. AppKit must
//! reach an attached object through the window's accessibility tree, and lose it once the
//! element stops attaching it. An object whose only owner is its attachment must stay
//! alive while attached, and an object that queries the view when it gets its parent
//! must not deadlock the window.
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
    use objc2::{
        class, msg_send,
        rc::{Retained, Weak},
        runtime::{AnyClass, AnyObject, ClassBuilder, Sel},
        sel,
    };
    use objc2_foundation::NSString;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::{
        cell::RefCell,
        ptr::NonNull,
        rc::Rc,
        sync::{
            OnceLock,
            atomic::{AtomicPtr, AtomicUsize, Ordering},
        },
        time::Duration,
    };

    /// The window's GPUIView, which reentrant elements query when they get a parent.
    static GPUI_VIEW: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
    /// How many times a reentrant element queried the view from its parent setter.
    static REENTRANT_QUERIES: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn set_parent_and_query_view(this: &AnyObject, _: Sel, parent: *mut AnyObject) {
        // SAFETY: Main-thread AppKit calls on live objects.
        unsafe {
            let _: () = msg_send![super(this, class!(NSAccessibilityElement)), setAccessibilityParent: parent];
            let view = GPUI_VIEW.load(Ordering::Acquire);
            if !view.is_null() {
                let _: *mut AnyObject = msg_send![view, accessibilityChildren];
                REENTRANT_QUERIES.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// An accessibility element that queries the GPUIView's children from
    /// `setAccessibilityParent:`.
    fn reentrant_element_class() -> &'static AnyClass {
        static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
        CLASS.get_or_init(|| {
            let mut builder = ClassBuilder::new(
                c"GPUIFixtureReentrantAccessibilityElement",
                class!(NSAccessibilityElement),
            )
            .expect("unique fixture class");
            // SAFETY: The method's signature matches `setAccessibilityParent:`.
            unsafe {
                builder.add_method(
                    sel!(setAccessibilityParent:),
                    set_parent_and_query_view as extern "C" fn(_, _, _),
                );
            }
            builder.register()
        })
    }

    /// Creates an element owned only by the returned attachment, and records a weak
    /// reference to it.
    fn fresh_element(latest: &RefCell<Option<Weak<AnyObject>>>) -> NativeAccessibilityElement {
        // SAFETY: Main-thread Foundation and AppKit calls on an object this fixture creates.
        let object: Retained<AnyObject> = unsafe {
            let object: *mut AnyObject = msg_send![reentrant_element_class(), new];
            let label = NSString::from_str("Fresh");
            let _: () = msg_send![object, setAccessibilityLabel: &*label];
            Retained::from_raw(object).expect("fresh accessibility element")
        };
        latest.replace(Some(Weak::from_retained(&object)));
        let pointer =
            NonNull::new(Retained::as_ptr(&object).cast_mut().cast()).expect("non-null element");
        // SAFETY: The owner keeps `object` alive, and it is used only on the main thread.
        unsafe { NativeAccessibilityElement::new(pointer, Rc::new(object)) }
    }

    struct Fixture {
        element: NativeAccessibilityElement,
        attached: bool,
        /// Whether each frame attaches a new element whose only owner is the attachment.
        fresh: bool,
        latest_fresh: Rc<RefCell<Option<Weak<AnyObject>>>>,
    }

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mut elements: Vec<_> = self
                .attached
                .then(|| self.element.clone())
                .into_iter()
                .collect();
            if self.fresh {
                elements.push(fresh_element(&self.latest_fresh));
            }
            div().size_full().child(
                div()
                    .id("pane")
                    .role(gpui::Role::Group)
                    .aria_label("Pane")
                    .size(px(100.))
                    .a11y_synthetic_children(move |builder| {
                        builder.attach_native_children(elements);
                    }),
            )
        }
    }

    fn gpui_view(window: WindowHandle<Fixture>, cx: &mut AsyncApp) -> Result<*mut AnyObject> {
        window
            .update(cx, |_, window, _| {
                match HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) {
                    Ok(RawWindowHandle::AppKit(handle)) => {
                        Some(handle.ns_view.as_ptr() as *mut AnyObject)
                    }
                    _ => None,
                }
            })
            .map_err(|_| anyhow!("window unavailable"))?
            .context("native view unavailable")
    }

    fn content_view(window: WindowHandle<Fixture>, cx: &mut AsyncApp) -> Result<*mut AnyObject> {
        let view = gpui_view(window, cx)?;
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

        GPUI_VIEW.store(gpui_view(window, cx)?, Ordering::Release);
        let latest_fresh = window
            .update(cx, |view, _, cx| {
                view.fresh = true;
                cx.notify();
                view.latest_fresh.clone()
            })
            .map_err(|_| anyhow!("window unavailable"))?;
        settle(cx).await;
        let fresh = latest_fresh
            .borrow()
            .as_ref()
            .and_then(Weak::load)
            .context("the adapter did not retain an element owned only by its attachment")?;
        ensure!(
            reaches(root, Retained::as_ptr(&fresh).cast_mut(), 16),
            "the element owned only by its attachment is not in the accessibility tree"
        );
        ensure!(
            REENTRANT_QUERIES.load(Ordering::Relaxed) > 0,
            "the adapter never gave the reentrant element its parent"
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
                    fresh: false,
                    latest_fresh: Rc::default(),
                })
            });
            cx.activate(true);
            // A deadlock in the adapter never returns to the run loop, so fail from a
            // watchdog thread instead.
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_secs(30));
                eprintln!("native_accessibility_children status=fail reason=timed out");
                std::process::exit(1);
            });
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

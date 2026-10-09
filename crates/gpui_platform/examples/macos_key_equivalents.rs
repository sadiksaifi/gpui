//! Native regression fixture for key-equivalent offers and exact-once key-down fallback.
//! Run with `cargo run -p gpui_platform --example macos_key_equivalents`.

#[cfg(target_os = "macos")]
fn main() {
    native::main();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("the key-equivalent fixture requires macOS");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
mod native {
    use gpui::{
        Context, FocusHandle, KeyDownEvent, Render, Window, WindowOptions, div, prelude::*,
    };
    use objc2::{
        class, msg_send,
        rc::Retained,
        runtime::{AnyObject, Bool},
        sel,
    };
    use objc2_foundation::{NSPoint, NSString};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::{cell::RefCell, rc::Rc, time::Duration};

    // NSEventModifierFlags and NSEventType values.
    const COMMAND: usize = 1 << 20;
    const CONTROL: usize = 1 << 18;
    const FUNCTION: usize = 1 << 23;
    const OPTION: usize = 1 << 19;
    const KEY_DOWN: usize = 10;

    struct Fixture {
        focus: FocusHandle,
        events: Rc<RefCell<Vec<(bool, KeyDownEvent)>>>,
    }

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .track_focus(&self.focus)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    let offering = window.is_offering_key_equivalent();
                    this.events.borrow_mut().push((offering, event.clone()));
                    if !offering || event.keystroke.key == "x" {
                        cx.stop_propagation();
                    }
                }))
        }
    }

    pub(super) fn main() {
        gpui_platform::application().run(|cx| {
            let events = Rc::new(RefCell::new(Vec::new()));
            let recorded = events.clone();
            let opening = cx.open_window(WindowOptions::default(), |window, cx| {
                cx.new(|cx| {
                    let focus = cx.focus_handle();
                    focus.focus(window, cx);
                    Fixture {
                        focus,
                        events: recorded,
                    }
                })
            });
            cx.activate(true);
            cx.spawn(async move |cx| {
                let handle = opening.await.expect("native fixture window");
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let view = handle
                    .update(cx, |_, window, _| {
                        let handle = HasWindowHandle::window_handle(window).expect("native handle");
                        let RawWindowHandle::AppKit(native) = handle.as_raw() else {
                            panic!("AppKit handle")
                        };
                        native.ns_view.as_ptr() as *mut AnyObject
                    })
                    .expect("fixture is open");
                // Native messages run outside a GPUI update because their callbacks update the
                // window.
                // SAFETY: `view` is the fixture's live GPUIView on the main thread, and every
                // message is a standard AppKit or Foundation method.
                unsafe {
                    let window: *mut AnyObject = msg_send![view, window];
                    let number: isize = msg_send![window, windowNumber];
                    let make_event = |text: &str, code: u16, repeat: bool, flags: usize| {
                        let text = NSString::from_str(text);
                        let event: *mut AnyObject = msg_send![
                            class!(NSEvent),
                            keyEventWithType: KEY_DOWN,
                            location: NSPoint::new(0., 0.),
                            modifierFlags: flags,
                            timestamp: 0.0f64,
                            windowNumber: number,
                            context: std::ptr::null_mut::<AnyObject>(),
                            characters: &*text,
                            charactersIgnoringModifiers: &*text,
                            isARepeat: Bool::new(repeat),
                            keyCode: code
                        ];
                        Retained::retain(event).expect("native key event")
                    };
                    let offer = |event: &Retained<AnyObject>| -> bool {
                        let handled: Bool = msg_send![view, performKeyEquivalent: &**event];
                        handled.as_bool()
                    };
                    let down = |event: &Retained<AnyObject>| {
                        let _: () = msg_send![view, keyDown: &**event];
                    };

                    let first = make_event("y", 16, false, COMMAND);
                    assert!(!offer(&first));
                    assert_eq!(events.borrow().len(), 1);
                    assert!(events.borrow()[0].0);
                    down(&first);
                    down(&first);
                    down(&first);
                    assert_eq!(
                        events.borrow().len(),
                        2,
                        "the same native event is delivered once"
                    );
                    assert!(!events.borrow()[1].0);

                    // Identical keys and zero timestamps still identify distinct native events.
                    let second = make_event("y", 16, true, COMMAND);
                    assert!(!offer(&second));
                    down(&second);
                    assert_eq!(events.borrow().len(), 4);
                    assert!(events.borrow()[3].1.is_held);

                    let bound = make_event("x", 7, false, COMMAND);
                    assert!(offer(&bound));
                    down(&bound);
                    assert_eq!(
                        events.borrow().len(),
                        5,
                        "a view action has already consumed the key"
                    );

                    let function = make_event("e", 14, false, FUNCTION);
                    assert!(
                        !offer(&function),
                        "Fn equivalents reach native menu arbitration"
                    );
                    assert_eq!(events.borrow().len(), 6);
                    down(&function);
                    assert_eq!(events.borrow().len(), 7);
                    assert!(!events.borrow()[6].0);

                    // A real native menu can claim a remapped shortcut after the view declines it.
                    let target: *mut AnyObject = msg_send![class!(NSMutableArray), array];
                    let menu: *mut AnyObject = msg_send![class!(NSMenu), new];
                    let _: () = msg_send![menu, setAutoenablesItems: Bool::NO];
                    let text = NSString::from_str(" ");
                    let item: *mut AnyObject = msg_send![class!(NSMenuItem), alloc];
                    let item: *mut AnyObject = msg_send![
                        item,
                        initWithTitle: &*text,
                        action: sel!(addObject:),
                        keyEquivalent: &*text
                    ];
                    let flags = COMMAND | CONTROL;
                    let _: () = msg_send![item, setKeyEquivalentModifierMask: flags];
                    let _: () = msg_send![item, setTarget: target];
                    let _: () = msg_send![menu, addItem: item];
                    let remapped = make_event(" ", 49, false, flags);
                    assert!(!offer(&remapped));
                    let claimed: Bool = msg_send![menu, performKeyEquivalent: &*remapped];
                    assert!(claimed.as_bool());
                    let actions: usize = msg_send![target, count];
                    assert_eq!(actions, 1);
                    assert_eq!(
                        events.borrow().len(),
                        8,
                        "the native menu claim produces no raw key down"
                    );
                    let _: () = msg_send![item, release];
                    let _: () = msg_send![menu, release];

                    let arrow = make_event("\u{f702}", 123, true, 0);
                    down(&arrow);
                    assert_eq!(events.borrow().len(), 9);
                    assert!(
                        events.borrow()[8].1.is_held,
                        "editing-selector fallback preserves repeat metadata"
                    );

                    let option_arrow = make_event("\u{f702}", 123, true, OPTION);
                    assert!(
                        !offer(&option_arrow),
                        "editing selectors retain the native offer phase"
                    );
                    assert_eq!(events.borrow().len(), 10);
                    assert!(events.borrow()[9].0);
                    down(&option_arrow);
                    assert_eq!(events.borrow().len(), 11);
                    assert!(!events.borrow()[10].0);
                    assert!(events.borrow()[10].1.is_held);

                    let escape = make_event("\u{1b}", 53, false, 0);
                    down(&escape);
                    assert_eq!(events.borrow().len(), 12);
                    assert_eq!(events.borrow()[11].1.keystroke.key, "escape");
                    assert!(!events.borrow()[11].0);
                }
                // Drive AppKit's real cancellation route, including currentEvent ownership.
                events.borrow_mut().clear();
                // SAFETY: As above.
                unsafe {
                    let window: *mut AnyObject = msg_send![view, window];
                    let number: isize = msg_send![window, windowNumber];
                    let text = NSString::from_str(".");
                    let event: *mut AnyObject = msg_send![
                        class!(NSEvent),
                        keyEventWithType: KEY_DOWN,
                        location: NSPoint::new(0., 0.),
                        modifierFlags: COMMAND,
                        timestamp: 0.0f64,
                        windowNumber: number,
                        context: std::ptr::null_mut::<AnyObject>(),
                        characters: &*text,
                        charactersIgnoringModifiers: &*text,
                        isARepeat: Bool::NO,
                        keyCode: 47u16
                    ];
                    let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
                    let _: () = msg_send![app, postEvent: event, atStart: Bool::NO];
                }
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                {
                    let events = events.borrow();
                    assert_eq!(
                        events.len(),
                        2,
                        "Command-Period has one offer and one ordinary delivery"
                    );
                    assert!(events[0].0);
                    assert!(!events[1].0);
                    assert_eq!(events[1].1.keystroke.key, ".");
                    assert!(events[1].1.keystroke.modifiers.platform);
                }
                println!("key_equivalents status=pass");
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }
}

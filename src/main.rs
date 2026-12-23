//! Jhotpot: a small menu bar app for screenshots of a window, a region or an entire page.
//!
//! The main thread owns all AppKit objects and the `App` state below. Captures and exports run on
//! worker threads and report back with `on_main`.

mod capture;
mod drawing;
mod export;
mod hotkeys;
mod overlay;
mod page;
mod permissions;
mod preview;
mod stitch;
mod target;
mod threads;

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSBeep, NSEventModifierFlags, NSImage, NSMenu, NSMenuItem,
    NSSquareStatusItemLength, NSStatusBar, NSStatusItem, NSWorkspace,
};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSString, ns_string};

use capture::{Camera, CaptureError, Shot};
use hotkeys::{ENTIRE_PAGE, ESCAPE, HotKey, SELECTION, Shortcut, VISIBLE_PART};
use overlay::{Overlay, ProgressPanel, Selection};
use page::Progress;
use permissions::{Permission, show_error};
use target::Window;
use threads::{on_main, run_in_background};

const MENU: [(&str, &Shortcut); 3] = [
    ("Capture Entire Page", &ENTIRE_PAGE),
    ("Capture Visible Part", &VISIBLE_PART),
    ("Capture Selection", &SELECTION),
];

/// Main thread state.
#[derive(Default)]
struct App {
    delegate: Option<Retained<Delegate>>,
    /// Kept alive for as long as the app runs.
    _status_item: Option<Retained<NSStatusItem>>,
    _hot_keys: Vec<HotKey>,
    /// The capture in progress, from its start until its result is shown.
    capture: Option<Capture>,
}

/// Everything that exists only during a capture. Dropping it cleans up.
#[derive(Default)]
struct Capture {
    /// Tells the worker to end early.
    stop: Arc<AtomicBool>,
    /// Registered only while there is something to cancel, so Esc works normally otherwise.
    _escape: Option<HotKey>,
    overlay: Option<Overlay>,
    panel: Option<ProgressPanel>,
}

thread_local! {
    static APP: RefCell<App> = RefCell::default();
}

/// Accesses the state. Do not call AppKit inside `f` if it could call back into this app.
fn app<R>(f: impl FnOnce(&mut App) -> R) -> R {
    APP.with_borrow_mut(f)
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "JhotpotDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: the signature matches the protocol.
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _: &NSNotification) {
            set_up(self.mtm(), self);
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _: &NSApplication) -> NSApplicationTerminateReply {
            if preview::may_quit(self.mtm()) {
                NSApplicationTerminateReply::TerminateNow
            } else {
                NSApplicationTerminateReply::TerminateCancel
            }
        }
    }

    // Menu and button actions, all with the standard signature.
    impl Delegate {
        #[unsafe(method(capture:))]
        fn capture(&self, item: &NSMenuItem) {
            shortcut_pressed(item.tag() as u32);
        }

        #[unsafe(method(stopCapture:))]
        fn stop_capture(&self, _: Option<&AnyObject>) {
            cancel(self.mtm());
        }
    }
);

fn main() {
    let mtm = MainThreadMarker::new().expect("main runs on the main thread");
    let ns_app = NSApplication::sharedApplication(mtm);
    // Same as LSUIElement, for when the binary is run outside its bundle.
    ns_app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let delegate = Delegate::alloc(mtm).set_ivars(());
    // SAFETY: the designated initializer of NSObject.
    let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
    ns_app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app(|a| a.delegate = Some(delegate));
    ns_app.run();
}

fn set_up(mtm: MainThreadMarker, delegate: &Delegate) {
    let installed = hotkeys::install(shortcut_pressed);
    let menu = NSMenu::new(mtm);
    let mut hot_keys = Vec::new();
    for (title, shortcut) in MENU {
        let hot_key = installed.then(|| HotKey::register(shortcut)).flatten();
        let item = menu_item(mtm, title, sel!(capture:), shortcut.key);
        // SAFETY: the delegate implements `capture:` and lives as long as the app.
        unsafe { item.setTarget(Some(delegate)) };
        item.setTag(shortcut.id as isize);
        item.setKeyEquivalentModifierMask(
            NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
        );
        match hot_key {
            Some(hot_key) => hot_keys.push(hot_key),
            None => {
                // The item still works; just do not promise a shortcut that does nothing.
                item.setKeyEquivalent(ns_string!(""));
                item.setToolTip(Some(ns_string!("The shortcut is used by another app.")));
            }
        }
        menu.addItem(&item);
    }
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&menu_item(mtm, "Quit Jhotpot", sel!(terminate:), "q"));

    let status_item = NSStatusBar::systemStatusBar().statusItemWithLength(NSSquareStatusItemLength);
    if let Some(button) = status_item.button(mtm) {
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            ns_string!("camera.viewfinder"),
            Some(ns_string!("Jhotpot")),
        );
        match image {
            Some(image) => {
                image.setTemplate(true);
                button.setImage(Some(&image));
            }
            None => button.setTitle(ns_string!("J")),
        }
    }
    status_item.setMenu(Some(&menu));
    app(|a| {
        a._status_item = Some(status_item);
        a._hot_keys = hot_keys;
    });
}

fn menu_item(
    mtm: MainThreadMarker,
    title: &str,
    action: objc2::runtime::Sel,
    key: &str,
) -> Retained<NSMenuItem> {
    // SAFETY: the actions used are implemented by their target or, for `terminate:`, by the
    // application.
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key),
        )
    }
}

/// Entry point for shortcuts and menu items. Leaves the event handler before doing any work.
fn shortcut_pressed(id: u32) {
    on_main(move |mtm| {
        if id == ESCAPE.id {
            return cancel(mtm);
        }
        if app(|a| a.capture.is_some()) {
            return NSBeep();
        }
        if !Permission::ScreenRecording.ensure(mtm) {
            return;
        }
        if id == VISIBLE_PART.id {
            capture_visible(mtm);
        } else if id == SELECTION.id {
            capture_selection(mtm);
        } else if id == ENTIRE_PAGE.id && Permission::Accessibility.ensure(mtm) {
            capture_page(mtm);
        }
    });
}

fn active_window(mtm: MainThreadMarker) -> Option<Window> {
    let front = NSWorkspace::sharedWorkspace().frontmostApplication();
    let window = target::active_window(front.map(|a| a.processIdentifier()));
    if window.is_none() {
        show_error(
            mtm,
            "There is no window to capture",
            "Open a window and try again.",
        );
    }
    window
}

fn capture_visible(mtm: MainThreadMarker) {
    let Some(window) = active_window(mtm) else {
        return;
    };
    app(|a| a.capture = Some(Capture::default()));
    run_in_background(move || {
        let result = Camera::window(window.id).and_then(|camera| camera.shot());
        on_main(move |mtm| finish(mtm, result.map(Some)));
    });
}

fn capture_selection(mtm: MainThreadMarker) {
    begin();
    let hint = "Drag to capture. Press Esc to cancel.";
    show_overlay(mtm, hint, |mtm, selection| {
        let Some(Selection { display, local, .. }) = selection else {
            return finish(mtm, Ok(None));
        };
        run_in_background(move || {
            // The overlay is excluded anyway; this lets the screen redraw without it.
            thread::sleep(Duration::from_millis(50));
            let result = Camera::display(display, local).and_then(|camera| camera.shot());
            on_main(move |mtm| finish(mtm, result.map(Some)));
        });
    });
}

fn capture_page(mtm: MainThreadMarker) {
    let Some(window) = active_window(mtm) else {
        return;
    };
    begin();
    run_in_background(move || {
        let area = target::find_scroll_area(&window);
        on_main(move |mtm| match area {
            // Esc was pressed while searching.
            _ if stop_flag().is_none_or(|stop| stop.load(Ordering::Relaxed)) => {
                finish(mtm, Ok(None));
            }
            Some(area) => scroll_page(mtm, window, area),
            None => {
                let hint = "Drag over the part that scrolls. Press Esc to cancel.";
                show_overlay(mtm, hint, move |mtm, selection| {
                    let Some(Selection { global: area, .. }) = selection else {
                        return finish(mtm, Ok(None));
                    };
                    // Use the window that was marked, even if another one was active.
                    let windows = target::windows();
                    let marked = target::front_at(&windows, area.mid()).unwrap_or(&window);
                    scroll_page(mtm, marked.clone(), area);
                });
            }
        });
    });
}

fn scroll_page(mtm: MainThreadMarker, window: Window, area: CGRect) {
    let area = target::intersection(area, window.bounds);
    let Some((delegate, stop)) = app(|a| a.delegate.clone()).zip(stop_flag()) else {
        return;
    };
    let panel = ProgressPanel::show(mtm, area, &delegate);
    let panel_frame = panel.frame(mtm);
    app(|a| {
        if let Some(capture) = &mut a.capture {
            capture.panel = Some(panel);
        }
    });
    run_in_background(move || {
        let progress = |progress| {
            let text = match progress {
                Progress::Scrolling => "Scrolling to the top…".to_string(),
                Progress::Captured(height) => format!("{height} px captured"),
                Progress::Paused => "Paused while pointer is here".to_string(),
            };
            on_main(move |_| {
                app(|a| {
                    if let Some(panel) = a.capture.as_ref().and_then(|c| c.panel.as_ref()) {
                        panel.set_status(&text);
                    }
                });
            });
        };
        let result = page::capture(&window, area, panel_frame, &stop, &progress);
        on_main(move |mtm| finish(mtm, result));
    });
}

/// Starts a capture that can be cancelled and must not have our previews in the way.
fn begin() {
    let capture = Capture {
        _escape: HotKey::register(&ESCAPE),
        ..Default::default()
    };
    app(|a| a.capture = Some(capture));
    preview::set_all_hidden(true);
}

/// Ends any capture: cleans up, then shows the picture or what went wrong.
fn finish(mtm: MainThreadMarker, result: Result<Option<Shot>, CaptureError>) {
    let capture = app(|a| a.capture.take());
    // Outside the borrow, because it removes windows.
    drop(capture);
    preview::set_all_hidden(false);
    match result {
        Ok(Some(shot)) => preview::show(mtm, shot),
        Ok(None) => {}
        Err(CaptureError::NotPermitted) => Permission::ScreenRecording.explain(mtm),
        Err(CaptureError::Failed(message)) => show_error(mtm, "The capture failed", &message),
    }
}

fn stop_flag() -> Option<Arc<AtomicBool>> {
    app(|a| a.capture.as_ref().map(|c| c.stop.clone()))
}

/// Esc or Stop: cancels the overlay, or ends scrolling and keeps what was captured.
fn cancel(mtm: MainThreadMarker) {
    if let Some(stop) = stop_flag() {
        stop.store(true, Ordering::Relaxed);
    }
    if close_overlay() {
        finish(mtm, Ok(None));
    }
}

/// Lets the user drag a rectangle. The overlay is gone when `done` is called.
fn show_overlay(
    mtm: MainThreadMarker,
    hint: &str,
    done: impl Fn(MainThreadMarker, Option<Selection>) + Send + Sync + 'static,
) {
    let finish: overlay::Finish = Arc::new(move |mtm, selection| {
        // False if it was cancelled in the meantime.
        if close_overlay() {
            done(mtm, selection);
        }
    });
    let overlay = Overlay::show(mtm, hint, finish);
    app(|a| {
        if let Some(capture) = &mut a.capture {
            capture.overlay = Some(overlay);
        }
    });
}

/// Returns whether there was an overlay.
fn close_overlay() -> bool {
    let overlay = app(|a| a.capture.as_mut().and_then(|c| c.overlay.take()));
    overlay.is_some()
}

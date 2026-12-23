//! Jhotpot: a small menu bar app for screenshots of a window, a region or an entire page.
//!
//! The main thread owns all AppKit objects and the `App` state below. Captures and exports run on
//! worker threads and report back with `on_main`.

mod capture;
mod export;
mod hotkeys;
mod overlay;
mod page;
mod permissions;
mod preview;
mod stitch;
mod target;

use std::cell::RefCell;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSBeep,
    NSEventModifierFlags, NSImage, NSMenu, NSMenuItem, NSRunningApplication,
    NSSquareStatusItemLength, NSStatusBar, NSStatusItem, NSWorkspace,
};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSString, ns_string};

use capture::{Camera, CaptureError, Shot};
use hotkeys::{ENTIRE_PAGE, ESCAPE, HotKey, SELECTION, Shortcut, VISIBLE_PART};
use overlay::{Overlay, ProgressPanel, Selection};
use page::{Control, Progress};
use permissions::{Permission, show_error};
use preview::Preview;
use target::Window;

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
    /// Set from the start of a capture until its result is shown.
    capturing: bool,
    /// Registered only during a capture, so Esc works normally otherwise.
    escape: Option<HotKey>,
    overlay: Option<Overlay>,
    /// Window whose scrollable area the user is asked to mark.
    marking: Option<Window>,
    panel: Option<ProgressPanel>,
    control: Option<Arc<Control>>,
    previews: Vec<Retained<Preview>>,
    preview_count: usize,
}

thread_local! {
    static APP: RefCell<App> = RefCell::default();
}

/// Accesses the state. Do not call AppKit inside `f` if it could call back into this app.
fn app<R>(f: impl FnOnce(&mut App) -> R) -> R {
    APP.with_borrow_mut(f)
}

/// Runs `f` on the main thread, after the current event.
fn on_main(f: impl FnOnce(MainThreadMarker) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        f(MainThreadMarker::new().expect("the main queue runs on the main thread"));
    });
}

fn run_in_background(f: impl FnOnce() + Send + 'static) {
    thread::spawn(move || objc2::rc::autoreleasepool(|_| f()));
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
        if app(|a| a.capturing) {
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

/// The active window and the bundle identifier of its app.
fn active_window(mtm: MainThreadMarker) -> Option<(Window, String)> {
    let front = NSWorkspace::sharedWorkspace().frontmostApplication();
    let window = target::active_window(front.as_ref().map(|a| a.processIdentifier()));
    if window.is_none() {
        show_error(
            mtm,
            "There is no window to capture",
            "Open a window and try again.",
        );
    }
    let window = window?;
    let bundle_id = NSRunningApplication::runningApplicationWithProcessIdentifier(window.pid)
        .and_then(|a| a.bundleIdentifier())
        .map_or(String::new(), |b| b.to_string());
    Some((window, bundle_id))
}

fn capture_visible(mtm: MainThreadMarker) {
    let Some((window, _)) = active_window(mtm) else {
        return;
    };
    app(|a| a.capturing = true);
    run_in_background(move || {
        let result = Camera::window(window.id).and_then(|camera| camera.shot());
        on_main(move |mtm| finish(mtm, result.map(Some)));
    });
}

fn capture_selection(mtm: MainThreadMarker) {
    begin();
    show_overlay(
        mtm,
        "Drag to capture. Press Esc to cancel.",
        |mtm, selection| {
            close_overlay();
            let Some(Selection { display, local, .. }) = selection else {
                return finish(mtm, Ok(None));
            };
            run_in_background(move || {
                // The overlay is excluded anyway; this lets the screen redraw without it.
                thread::sleep(Duration::from_millis(50));
                let result = Camera::display(display, local).and_then(|camera| camera.shot());
                on_main(move |mtm| finish(mtm, result.map(Some)));
            });
        },
    );
}

fn capture_page(mtm: MainThreadMarker) {
    let Some((window, bundle_id)) = active_window(mtm) else {
        return;
    };
    begin();
    run_in_background(move || {
        let area = target::find_scroll_area(&window, &bundle_id);
        on_main(move |mtm| match area {
            // Esc was pressed while searching.
            _ if app(|a| a.control.as_ref().is_none_or(|c| c.stopped())) => finish(mtm, Ok(None)),
            Some(area) => scroll_page(mtm, window, area),
            None => {
                app(|a| a.marking = Some(window));
                show_overlay(
                    mtm,
                    "Drag over the part that scrolls. Press Esc to cancel.",
                    area_marked,
                );
            }
        });
    });
}

/// The user marked the scrollable area by hand.
fn area_marked(mtm: MainThreadMarker, selection: Option<Selection>) {
    close_overlay();
    let marked = app(|a| a.marking.take());
    let (Some(window), Some(selection)) = (marked, selection) else {
        return finish(mtm, Ok(None));
    };
    // Use the window that was marked, even if another one was active.
    let window = target::window_at(selection.global.mid()).unwrap_or(window);
    scroll_page(mtm, window, selection.global);
}

fn scroll_page(mtm: MainThreadMarker, window: Window, area: CGRect) {
    let area = target::intersection(area, window.bounds);
    let Some((delegate, control)) = app(|a| a.delegate.clone().zip(a.control.clone())) else {
        return;
    };
    let panel = ProgressPanel::show(mtm, area, &delegate);
    control.set_panel(panel.frame(mtm));
    app(|a| a.panel = Some(panel));
    run_in_background(move || {
        let progress = |progress| {
            let text = match progress {
                Progress::Scrolling => "Scrolling to the top…".to_string(),
                Progress::Captured(height) => format!("{height} px captured"),
                Progress::Paused => "Paused while pointer is here".to_string(),
            };
            on_main(move |_| {
                app(|a| {
                    if let Some(panel) = &a.panel {
                        panel.set_status(&text);
                    }
                });
            });
        };
        let result = page::capture(&window, area, &control, &progress);
        on_main(move |mtm| finish(mtm, result));
    });
}

/// Starts a capture that can be cancelled and must not have our previews in the way.
fn begin() {
    let escape = HotKey::register(&ESCAPE);
    let previews = app(|a| {
        a.capturing = true;
        a.escape = escape;
        a.control = Some(Arc::default());
        a.previews.clone()
    });
    for preview in previews {
        preview.set_hidden(true);
    }
}

/// Ends any capture: cleans up, then shows the picture or what went wrong.
fn finish(mtm: MainThreadMarker, result: Result<Option<Shot>, CaptureError>) {
    let (panel, escape, control, previews) = app(|a| {
        a.capturing = false;
        a.marking = None;
        (
            a.panel.take(),
            a.escape.take(),
            a.control.take(),
            a.previews.clone(),
        )
    });
    drop((panel, escape));
    if control.is_some() {
        for preview in previews {
            preview.set_hidden(false);
        }
    }
    match result {
        Ok(Some(shot)) => {
            let id = app(|a| {
                a.preview_count += 1;
                a.preview_count
            });
            let preview = Preview::show(mtm, id, shot);
            app(|a| a.previews.push(preview));
        }
        Ok(None) => {}
        Err(CaptureError::NotPermitted) => Permission::ScreenRecording.explain(mtm),
        Err(CaptureError::Failed(message)) => show_error(mtm, "The capture failed", &message),
    }
}

/// Esc or Stop: cancels the overlay, or ends scrolling and keeps what was captured.
fn cancel(mtm: MainThreadMarker) {
    if let Some(control) = app(|a| a.control.clone()) {
        control.stop();
    }
    let was_marking = app(|a| a.marking.is_some());
    if close_overlay() || was_marking {
        finish(mtm, Ok(None));
    }
}

fn show_overlay(mtm: MainThreadMarker, hint: &str, done: fn(MainThreadMarker, Option<Selection>)) {
    let overlay = Overlay::show(mtm, hint, done);
    app(|a| a.overlay = Some(overlay));
}

/// Returns whether there was an overlay.
fn close_overlay() -> bool {
    let overlay = app(|a| a.overlay.take());
    overlay.is_some()
}

fn find_preview(id: usize) -> Option<Retained<Preview>> {
    app(|a| a.previews.iter().find(|p| p.id() == id).cloned())
}

fn preview_closed(id: usize) {
    let closed = app(|a| {
        let index = a.previews.iter().position(|p| p.id() == id)?;
        Some(a.previews.swap_remove(index))
    });
    // Released here, outside the borrow, together with its window and picture.
    drop(closed);
}

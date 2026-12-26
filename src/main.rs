//! Jhotpot: a small menu bar app for screenshots of a window, a region or an entire page.
//!
//! The main thread owns all AppKit objects and the `App` state below. Captures and exports run on
//! worker threads and report back with `on_main`.

mod about;
mod access;
mod capture;
mod crop;
mod document;
mod drawing;
mod export;
mod hotkeys;
mod library;
mod look;
mod marks;
mod overlay;
mod page;
mod permissions;
mod preview;
mod recorder;
mod scrollbar;
mod settings;
mod sheet;
mod stack;
mod stitch;
mod target;
mod text;
mod threads;
mod thumbnail;
mod viewer;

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
    NSApplicationTerminateReply, NSBeep, NSEventModifierFlags, NSImage, NSMenu, NSMenuDelegate,
    NSMenuItem, NSSquareStatusItemLength, NSStatusBar, NSStatusItem, NSWindow, NSWorkspace,
};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSString, ns_string};

use capture::{Camera, CaptureError, Shot};
use hotkeys::{ACTIONS, ESCAPE_ID, ESCAPE_KEY, HotKey, PAGE, SELECTION, Shortcut, WINDOW};
use overlay::{Overlay, ProgressPanel, Selection};
use permissions::{Permission, show_error};
use settings::{After, Settings};
use target::Window;
use threads::{Work, later, on_main, run_in_background};

/// Main thread state.
#[derive(Default)]
struct App {
    delegate: Option<Retained<Delegate>>,
    status_item: Option<Retained<NSStatusItem>>,
    /// The menu item about a missing permission, and the line below it.
    warning: Vec<Retained<NSMenuItem>>,
    /// The menu items in the order of `ACTIONS`.
    captures: Vec<Retained<NSMenuItem>>,
    /// The shortcuts work for as long as these exist.
    hot_keys: Vec<HotKey>,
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
    /// Our own windows that were taken off screen to not be in the way.
    hidden: Vec<Retained<NSWindow>>,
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
            if !preview::may_quit() {
                NSApplicationTerminateReply::TerminateCancel
            } else if threads::quit_must_wait() {
                NSApplicationTerminateReply::TerminateLater
            } else {
                NSApplicationTerminateReply::TerminateNow
            }
        }
    }

    // SAFETY: the signature matches the protocol.
    unsafe impl NSMenuDelegate for Delegate {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, _: &NSMenu) {
            let missing = Permission::first_missing();
            let items = app(|a| a.warning.clone());
            for item in &items {
                item.setHidden(missing.is_none());
            }
            if let (Some(item), Some(permission)) = (items.first(), missing) {
                let title = format!("Allow {}…", permission.name());
                item.setTitle(&NSString::from_str(&title));
            }
        }
    }

    // Menu and button actions, all with the standard signature.
    impl Delegate {
        #[unsafe(method(capture:))]
        fn capture(&self, item: &NSMenuItem) {
            shortcut_pressed(item.tag() as u32);
        }

        #[unsafe(method(showCaptures:))]
        fn show_captures(&self, _: Option<&AnyObject>) {
            preview::show_stack(self.mtm());
            forget_shown_windows();
        }

        #[unsafe(method(showSettings:))]
        fn show_settings(&self, _: Option<&AnyObject>) {
            settings::show(self.mtm());
            forget_shown_windows();
        }

        #[unsafe(method(showAbout:))]
        fn show_about(&self, _: Option<&AnyObject>) {
            about::show(self.mtm());
            forget_shown_windows();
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
    // Left over from last time.
    run_in_background(|| export::tidy_drag_folder(Duration::ZERO));
    let installed = hotkeys::install(shortcut_pressed);
    let menu = NSMenu::new(mtm);
    menu.setDelegate(Some(ProtocolObject::from_ref(delegate)));
    // Only shown while a permission is missing; see `menuNeedsUpdate:`.
    let warning = own_item(mtm, delegate, "", sel!(showSettings:), "");
    warning.setImage(Some(&look::symbol("exclamationmark.triangle", "")));
    let line = NSMenuItem::separatorItem(mtm);
    menu.addItem(&warning);
    menu.addItem(&line);
    menu.addItem(&NSMenuItem::sectionHeaderWithTitle(
        ns_string!("Capture"),
        mtm,
    ));
    let items = ACTIONS.map(|action| {
        let item = own_item(mtm, delegate, action.name, sel!(capture:), "");
        item.setTag(action.id as isize);
        item.setImage(Some(&look::symbol(action.image, "")));
        menu.addItem(&item);
        item
    });
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    let captures = own_item(mtm, delegate, "Captures…", sel!(showCaptures:), "");
    captures.setImage(Some(&look::symbol("square.stack", "")));
    menu.addItem(&captures);
    let settings = own_item(mtm, delegate, "Settings…", sel!(showSettings:), ",");
    settings.setImage(Some(&look::symbol("gearshape", "")));
    menu.addItem(&settings);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&own_item(
        mtm,
        delegate,
        "About Jhotpot",
        sel!(showAbout:),
        "",
    ));
    menu.addItem(&menu_item(mtm, "Quit Jhotpot", sel!(terminate:), "q"));

    let status_item = NSStatusBar::systemStatusBar().statusItemWithLength(NSSquareStatusItemLength);
    status_item.setMenu(Some(&menu));
    app(|a| {
        a.status_item = Some(status_item);
        a.captures = items.into();
        a.warning = vec![warning, line];
    });
    if installed {
        use_shortcuts();
    }
    set_icon(mtm, &look::menu_bar_icon());
    NSApplication::sharedApplication(mtm).setMainMenu(Some(&edit_menu(mtm)));
    settings::show_once(mtm);
}

/// Turns the shortcuts on as the user has chosen them, and shows them in the menu.
fn use_shortcuts() {
    pause_shortcuts();
    let items = app(|a| a.captures.clone());
    for (action, item) in ACTIONS.into_iter().zip(items) {
        let shortcut = Shortcut::load(action);
        let hot_key = shortcut
            .as_ref()
            .and_then(|s| HotKey::register(action.id, s));
        let none = ("", NSEventModifierFlags::empty());
        let ((key, flags), problem) = match (&shortcut, &hot_key) {
            (Some(shortcut), Some(_)) => ((shortcut.key.as_str(), shortcut.flags()), None),
            // The item works without one too; just do not promise a shortcut that does nothing.
            (Some(_), None) => (
                none,
                Some(ns_string!("The shortcut is used by another app.")),
            ),
            (None, _) => (none, None),
        };
        item.setKeyEquivalent(&NSString::from_str(key));
        item.setKeyEquivalentModifierMask(flags);
        item.setToolTip(problem);
        app(|a| a.hot_keys.extend(hot_key));
    }
}

/// Turns the shortcuts off until `use_shortcuts`.
fn pause_shortcuts() {
    app(|a| a.hot_keys.clear());
}

fn set_icon(mtm: MainThreadMarker, image: &NSImage) {
    let status_item = app(|a| a.status_item.clone());
    if let Some(button) = status_item.and_then(|item| item.button(mtm)) {
        image.setAccessibilityDescription(Some(ns_string!("Jhotpot")));
        button.setImage(Some(image));
    }
}

/// Never visible, because the app has no menu bar of its own, but it makes the shortcuts work in
/// windows and text fields. An upper case key means that Shift is held.
fn edit_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let edit = NSMenu::new(mtm);
    for (title, action, key) in [
        ("Undo", sel!(undoMark:), "z"),
        ("Redo", sel!(redoMark:), "Z"),
        ("Cut", sel!(cut:), "x"),
        ("Copy", sel!(copy:), "c"),
        ("Copy Text", sel!(copyText:), "C"),
        ("Paste", sel!(paste:), "v"),
        ("Select All", sel!(selectAll:), "a"),
        ("Save", sel!(savePng:), "s"),
        // Text fields know this one. Without them, the window with the captures deletes.
        ("Delete", sel!(deleteToBeginningOfLine:), "\u{8}"),
        ("Close", sel!(performClose:), "w"),
    ] {
        edit.addItem(&menu_item(mtm, title, action, key));
    }
    let item = NSMenuItem::new(mtm);
    item.setSubmenu(Some(&edit));
    let menu = NSMenu::new(mtm);
    menu.addItem(&item);
    menu
}

/// A menu item with its own target.
fn own_item(
    mtm: MainThreadMarker,
    target: &AnyObject,
    title: &str,
    action: objc2::runtime::Sel,
    key: &str,
) -> Retained<NSMenuItem> {
    let item = menu_item(mtm, title, action, key);
    // SAFETY: the target implements the action, and exists for as long as the menu can be used.
    unsafe { item.setTarget(Some(target)) };
    item
}

fn menu_item(
    mtm: MainThreadMarker,
    title: &str,
    action: objc2::runtime::Sel,
    key: &str,
) -> Retained<NSMenuItem> {
    // SAFETY: the actions used are implemented by their target or, for the standard ones, by the
    // application, its windows and its text fields.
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
        if id == ESCAPE_ID {
            return cancel(mtm);
        }
        // Nothing else gets the mouse or the keyboard while a dialog is open.
        let dialog = NSApplication::sharedApplication(mtm)
            .modalWindow()
            .is_some();
        if dialog || app(|a| a.capture.is_some()) {
            return NSBeep();
        }
        if !Permission::ScreenRecording.ensure(mtm) {
            return;
        }
        if id == WINDOW.id {
            capture_visible(mtm);
        } else if id == SELECTION.id {
            capture_selection(mtm);
        } else if id == PAGE.id && Permission::Accessibility.ensure(mtm) {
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

const NO_PAGE: &str = "whole window, because the page was not found";

fn capture_visible(mtm: MainThreadMarker) {
    let Some(window) = active_window(mtm) else {
        return;
    };
    let only_page = Settings::load().only_page && target::is_browser(&window);
    if only_page && !Permission::Accessibility.ensure(mtm) {
        return;
    }
    app(|a| a.capture = Some(Capture::default()));
    show_busy(mtm);
    run_in_background(move || {
        let result = Camera::window(window.id).and_then(|camera| {
            // First the picture, because finding the page can take a few seconds.
            let mut shot = camera.shot()?;
            if only_page {
                let page = target::find_web_page(&window)
                    .and_then(|area| page::crop_for(&camera, &window, area).ok());
                match page {
                    Some(p) => {
                        let cropped = shot.frame.crop(p.x, p.y, p.width, p.height);
                        shot.frame = Arc::new(cropped);
                    }
                    None => shot.remark = Some(NO_PAGE),
                }
            }
            Ok(shot)
        });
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
    show_busy(mtm);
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
    let slow = Settings::load().slow_pages;
    run_in_background(move || {
        let progress = |progress| {
            on_main(move |_| {
                app(|a| {
                    if let Some(panel) = a.capture.as_ref().and_then(|c| c.panel.as_ref()) {
                        panel.update(progress);
                    }
                });
            });
        };
        let result = page::capture(&window, area, panel_frame, &stop, slow, &progress);
        on_main(move |mtm| finish(mtm, result));
    });
}

/// Starts a capture that can be cancelled and must not have our windows in the way.
fn begin() {
    let mut hidden: Vec<_> = preview::window().into_iter().collect();
    hidden.extend(settings::window());
    hidden.extend(about::window());
    hidden.retain(|window| window.isVisible());
    for window in &hidden {
        window.orderOut(None);
    }
    let capture = Capture {
        _escape: HotKey::register(ESCAPE_ID, &Shortcut::new(ESCAPE_KEY, 0, "")),
        hidden,
        ..Default::default()
    };
    app(|a| a.capture = Some(capture));
}

/// A window that the user opened again during a capture does not have to be brought back after it.
/// It may have been closed by then.
fn forget_shown_windows() {
    app(|a| {
        if let Some(capture) = &mut a.capture {
            capture.hidden.retain(|window| !window.isVisible());
        }
    });
}

/// Ends any capture: cleans up, then shows the picture or what went wrong.
fn finish(mtm: MainThreadMarker, result: Result<Option<Shot>, CaptureError>) {
    let capture = app(|a| a.capture.take());
    // Outside the borrow, because it shows and removes windows.
    for window in capture.iter().flat_map(|c| &c.hidden) {
        window.orderFrontRegardless();
    }
    drop(capture);
    set_icon(mtm, &look::menu_bar_icon());
    settings::keep_watching();
    match result {
        Ok(Some(shot)) => deliver(mtm, shot),
        Ok(None) => {}
        Err(CaptureError::NotPermitted) => settings::show(mtm),
        Err(CaptureError::Failed(message)) => show_error(mtm, "The capture failed", &message),
    }
}

/// Does what the user chose for finished captures.
fn deliver(mtm: MainThreadMarker, mut shot: Shot) {
    let settings = Settings::load();
    // Do not copy or save something else than what was asked for without a word.
    let as_expected = shot.note.is_none() && shot.remark.is_none();
    if settings.after == After::Preview || !as_expected {
        return preview::show(mtm, shot);
    }
    let work = Work::start();
    run_in_background(move || {
        let (frame, scale) = (&shot.frame, shot.scale);
        let saved = match settings.after {
            After::Save => {
                export::save_to_folder(frame, scale, settings.format(), &settings.folder)
                    .map(|_| None)
            }
            _ => export::png_data(frame, scale).map(Some),
        };
        on_main(move |mtm| {
            let result = saved.and_then(|data| data.map_or(Ok(()), export::copy_to_clipboard));
            work.finish(mtm, result.is_ok());
            match result {
                Ok(()) => confirm_with_icon(mtm),
                Err(message) => {
                    // The picture is not lost: it can still be saved from the preview.
                    shot.note = Some(message);
                    preview::show(mtm, shot);
                }
            }
        });
    });
}

/// Shows in the menu bar that a capture goes on, for when nothing else does yet. `finish` ends it.
fn show_busy(mtm: MainThreadMarker) {
    set_icon(mtm, &look::symbol("hourglass", "Working"));
}

/// Shows a check mark in the menu bar for a moment, when nothing else tells that it worked.
fn confirm_with_icon(mtm: MainThreadMarker) {
    set_icon(mtm, &look::symbol("checkmark", "Done"));
    later(Duration::from_millis(1500), |mtm| {
        set_icon(mtm, &look::menu_bar_icon());
    });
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

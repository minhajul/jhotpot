//! The window that explains the permissions and the shortcuts. It opens on the first start and
//! whenever a permission is missing, so nobody has to guess why a capture did not happen.

use std::cell::{Cell, OnceCell, RefCell};
use std::process::Command;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSButton, NSColor, NSImageView, NSTextField, NSWindow,
    NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSBundle, NSObject, NSObjectProtocol, NSString, NSUserDefaults, ns_string};

use crate::hotkeys::{ENTIRE_PAGE, SELECTION, VISIBLE_PART};
use crate::look::{self, Card};
use crate::permissions::{Permission, activate, show_error};
use crate::threads::later;

const WIDTH: f64 = 520.0;
const MARGIN: f64 = 28.0;

/// One permission in the window.
struct Row {
    permission: Permission,
    status: Retained<NSTextField>,
    allow: Retained<NSButton>,
}

#[derive(Default)]
struct Ivars {
    window: OnceCell<Retained<NSWindow>>,
    rows: RefCell<Vec<Row>>,
    /// Shown when macOS still says no after the user was asked.
    help: OnceCell<Retained<Card>>,
    /// The permissions are being checked every second, because the window is open.
    watching: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "JhotpotWelcome"]
    struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    // Button actions, all with the standard signature.
    impl Controller {
        #[unsafe(method(allow:))]
        fn allow(&self, button: &NSButton) {
            // The tag is the index of the row.
            let permission = self.ivars().rows.borrow()[button.tag() as usize].permission;
            permission.ask();
            self.refresh();
        }

        #[unsafe(method(startOver:))]
fn start_over(&self, _: Option<&AnyObject>) {
            for permission in self.refused() {
                if let Err(message) = permission.reset() {
                    show_error(self.mtm(), "The permission could not be reset", &message);
                }
            }
            self.refresh();
        }

        #[unsafe(method(reopen:))]
        fn reopen(&self, _: Option<&AnyObject>) {
            reopen_app(self.mtm());
        }

        #[unsafe(method(done:))]
        fn done(&self, _: Option<&AnyObject>) {
            if let Some(window) = self.ivars().window.get() {
                window.close();
            }
        }
    }
);

thread_local! {
    /// Created when first opened, then kept.
    static WINDOW: OnceCell<Retained<Controller>> = const { OnceCell::new() };
}

pub fn show(mtm: MainThreadMarker) {
    let controller = WINDOW.with(|w| w.get_or_init(|| Controller::new(mtm)).clone());
    controller.refresh();
    activate(mtm);
    if let Some(window) = controller.ivars().window.get() {
        window.makeKeyAndOrderFront(None);
    }
    if !controller.ivars().watching.replace(true) {
        watch();
    }
}

/// Opens the window on the very first start.
pub fn show_once(mtm: MainThreadMarker) {
    let defaults = NSUserDefaults::standardUserDefaults();
    let key = ns_string!("welcomed");
    if !defaults.boolForKey(key) {
        defaults.setBool_forKey(true, key);
        show(mtm);
    }
}

/// The window, if it was ever opened.
pub fn window() -> Option<Retained<NSWindow>> {
    WINDOW.with(|w| w.get().and_then(|c| c.ivars().window.get().cloned()))
}

/// macOS does not tell when a permission changes, so look once a second, but only while the
/// window is open.
fn watch() {
    later(Duration::from_secs(1), |_| {
        let controller = WINDOW.with(|w| w.get().cloned());
        let Some(controller) = controller else { return };
        if window().is_some_and(|w| w.isVisible()) {
            controller.refresh();
            watch();
        } else {
            controller.ivars().watching.set(false);
        }
    });
}

/// Screen Recording only takes effect in a new process.
fn reopen_app(mtm: MainThreadMarker) {
    let path = NSBundle::mainBundle().bundlePath().to_string();
    // Wait for this process to end first, or the new one could not register the shortcuts.
    let script = "while kill -0 \"$1\" 2>/dev/null; do sleep 0.1; done; open \"$2\"";
    let started = Command::new("/bin/sh")
        .args(["-c", script, "sh", &std::process::id().to_string(), &path])
        .spawn();
    match started {
        Ok(_) => NSApplication::sharedApplication(mtm).terminate(None),
        Err(error) => show_error(
            mtm,
            "Please quit and open Jhotpot again",
            &error.to_string(),
        ),
    }
}

impl Controller {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        // SAFETY: the designated initializer of NSObject.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        let label = NSColor::labelColor();
        let quiet = NSColor::secondaryLabelColor();
        let content = CGSize::new(WIDTH, 640.0);
        let page = Card::new(mtm, content, &NSColor::windowBackgroundColor(), 0.0);
        let width = WIDTH - 2.0 * MARGIN;

        let logo = NSImageView::imageViewWithImage(&look::logo(), mtm);
        logo.setFrameSize(CGSize::new(56.0, 56.0));
        page.add(&logo, MARGIN, 44.0);
        let title = look::label(
            mtm,
            "The whole page, in one screenshot.",
            22.0,
            look::bold(),
            &label,
        );
        page.add(&title, MARGIN, 114.0);
        let intro = paragraph(
            mtm,
            "macOS asks for your permission before an app may see or scroll other apps. \
             Pictures stay on this Mac: Jhotpot never uses the network.",
            13.0,
            width,
            &quiet,
        );
        page.add(&intro, MARGIN, 148.0);

        let mut y = 148.0 + intro.frame().size.height + 20.0;
        let mut rows = Vec::new();
        for (i, (permission, name, reason)) in [
            (
                Permission::ScreenRecording,
                "Screen Recording",
                "To take any picture. macOS lists it as Screen & System Audio Recording; \
                 Jhotpot does not record sound.",
            ),
            (
                Permission::Accessibility,
                "Accessibility",
                "To scroll the page for you when you capture an entire page. The other captures \
                 work without it.",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let size = CGSize::new(width, 82.0);
            let surface = label.colorWithAlphaComponent(0.06);
            let card = Card::new(mtm, size, &surface, 12.0);
            card.add(
                &look::label(mtm, name, 14.0, look::semibold(), &label),
                16.0,
                14.0,
            );
            let reason = paragraph(mtm, reason, 12.0, width - 150.0, &quiet);
            card.add(&reason, 16.0, 36.0);
            let status = look::label(mtm, "✓ Allowed", 13.0, look::semibold(), &label);
            let x = width - 16.0 - status.frame().size.width;
            card.add(&status, x, 15.0);
            let allow = this.button("Allow…", sel!(allow:), i);
            card.add(&allow, width - 14.0 - allow.frame().size.width, 12.0);

            page.add(&card, MARGIN, y);
            y += size.height + 10.0;
            rows.push(Row {
                permission,
                status,
                allow,
            });
        }
        this.ivars().rows.replace(rows);

        let help = Card::new(mtm, CGSize::new(width, 32.0), &NSColor::clearColor(), 0.0);
        let question = "Already on in System Settings?";
        help.add(
            &look::label(mtm, question, 12.0, look::regular(), &quiet),
            16.0,
            8.0,
        );
        let mut x = width;
        for (title, action, tip) in [
            (
                "Start Over",
                sel!(startOver:),
                "Makes macOS forget its answer for Jhotpot and ask again",
            ),
            (
                "Reopen Jhotpot",
                sel!(reopen:),
                "Screen Recording only takes effect after that",
            ),
        ] {
            let button = this.button(title, action, 0);
            button.setToolTip(Some(&NSString::from_str(tip)));
            x -= button.frame().size.width;
            help.add(&button, x, 0.0);
            x -= 6.0;
        }
        page.add(&help, MARGIN, y);
        let _ = this.ivars().help.set(help);
        y += 56.0;
        for (name, shortcut) in [
            ("Entire page", &ENTIRE_PAGE),
            ("Visible part of a window", &VISIBLE_PART),
            ("Selection", &SELECTION),
        ] {
            let keys = look::label(
                mtm,
                &format!("⇧ ⌘ {}", shortcut.key),
                13.0,
                look::semibold(),
                &label,
            );
            page.add(&keys, MARGIN, y);
            page.add(
                &look::label(mtm, name, 13.0, look::regular(), &label),
                MARGIN + 72.0,
                y,
            );
            y += 24.0;
        }
        let done = this.button("Done", sel!(done:), 0);
        done.setKeyEquivalent(ns_string!("\r"));
        done.setFrameSize(CGSize::new(92.0, 32.0));
        page.add(&done, WIDTH - MARGIN - 92.0, y - 32.0);
        let size = CGSize::new(WIDTH, y + 20.0);
        page.setFrameSize(size);

        // SAFETY: the designated initializer, called once on a new object. We own the window
        // through `Retained`, so AppKit must not release it as well.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                CGRect::new(CGPoint::ZERO, size),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::FullSizeContentView,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        window.setTitle(ns_string!("Welcome to Jhotpot"));
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setTitlebarAppearsTransparent(true);
        window.setContentView(Some(&page));
        window.center();
        let _ = this.ivars().window.set(window);
        this
    }

    fn button(&self, title: &str, action: Sel, row: usize) -> Retained<NSButton> {
        // SAFETY: this object implements the actions and is never released.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(self),
                Some(action),
                self.mtm(),
            )
        };
        button.setTag(row as isize);
        button
    }

    /// Permissions that are still missing although the user was asked.
    fn refused(&self) -> Vec<Permission> {
        let rows = self.ivars().rows.borrow();
        let permissions = rows.iter().map(|row| row.permission);
        permissions.filter(|p| p.asked() && !p.granted()).collect()
    }

    /// Shows for each permission whether it is there, and what to do if not.
    fn refresh(&self) {
        for row in &*self.ivars().rows.borrow() {
            let granted = row.permission.granted();
            row.status.setHidden(!granted);
            row.allow.setHidden(granted);
        }
        if let Some(help) = self.ivars().help.get() {
            help.setHidden(self.refused().is_empty());
        }
    }
}

fn paragraph(
    mtm: MainThreadMarker,
    text: &str,
    size: f64,
    width: f64,
    color: &NSColor,
) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    label.setFont(Some(&look::font(size, look::regular())));
    label.setTextColor(Some(color));
    label.setSelectable(false);
    let height = label.sizeThatFits(CGSize::new(width, 400.0)).height;
    label.setFrameSize(CGSize::new(width, height));
    label
}

//! The window that explains the permissions and the shortcuts. It opens on the first start and
//! whenever a permission is missing, so nobody has to guess why a capture did not happen.

use std::cell::{Cell, OnceCell, RefCell};
use std::process::Command;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSButton, NSColor, NSTextField, NSWindow};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSBundle, NSObject, NSObjectProtocol, NSString, NSUserDefaults, ns_string};

use crate::hotkeys::{ENTIRE_PAGE, SELECTION, VISIBLE_PART};
use crate::look::{self, Card};
use crate::permissions::{Permission, activate, show_error};
use crate::sheet::{INNER, Sheet, add_right, button};
use crate::threads::later;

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
    keep_watching();
}

/// Keeps the window up to date while it is open. Call it after bringing the window back.
pub fn keep_watching() {
    if let Some(controller) = WINDOW.with(|w| w.get().cloned())
        && window().is_some_and(|w| w.isVisible())
        && !controller.ivars().watching.replace(true)
    {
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
        Ok(mut waiting) => {
            NSApplication::sharedApplication(mtm).terminate(None);
            // Still here, so the user did not want to quit after all.
            let _ = waiting.kill();
            let _ = waiting.wait();
        }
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
        let mut sheet = Sheet::new(
            mtm,
            "The whole page, in one screenshot.",
            "macOS asks for your permission before an app may see or scroll other apps. \
             Pictures stay on this Mac: Jhotpot never uses the network.",
        );
        let text = NSColor::labelColor();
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
                "Only to scroll an entire page for you, and for the option to hide browser tabs.",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let card = sheet.card(82.0);
            sheet.name(&card, 0.0, name, reason);
            let status = look::label(mtm, "✓ Allowed", 13.0, look::semibold(), &text);
            add_right(&card, &status, 24.0);
            let allow = button(mtm, "Allow…", &this, sel!(allow:));
            allow.setTag(i as isize);
            add_right(&card, &allow, 24.0);
            rows.push(Row {
                permission,
                status,
                allow,
            });
        }
        this.ivars().rows.replace(rows);

        let help = Card::new(mtm, CGSize::new(INNER, 32.0), &NSColor::clearColor(), 0.0);
        let question = sheet.paragraph("Already on in System Settings?", 12.0, 220.0);
        help.add(&question, 16.0, 8.0);
        let mut x = INNER;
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
            let button = button(mtm, title, &this, action);
            button.setToolTip(Some(&NSString::from_str(tip)));
            x -= button.frame().size.width;
            help.add(&button, x, 0.0);
            x -= 6.0;
        }
        sheet.add(&help, 0.0);
        let _ = this.ivars().help.set(help);
        sheet.space(56.0);

        for (name, shortcut) in [
            ("Entire page", &ENTIRE_PAGE),
            ("Visible part of a window", &VISIBLE_PART),
            ("Selection", &SELECTION),
        ] {
            let keys = format!("⇧ ⌘ {}", shortcut.key);
            sheet.add(&look::label(mtm, &keys, 13.0, look::semibold(), &text), 0.0);
            sheet.add(&look::label(mtm, name, 13.0, look::regular(), &text), 72.0);
            sheet.space(24.0);
        }
        let window = sheet.into_window("Welcome to Jhotpot");
        let _ = this.ivars().window.set(window);
        this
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

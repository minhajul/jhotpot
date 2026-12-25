//! The permissions, as a card for the settings window: what is allowed, what is missing and how to
//! fix it. It is a single line when there is nothing to do.

use std::cell::OnceCell;
use std::process::Command;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSButton, NSColor, NSTextField};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSBundle, NSObject, NSObjectProtocol, NSString};

use crate::look::{self, Card};
use crate::permissions::{Permission, show_error};
use crate::sheet::{INNER, Rows, SHORT, TALL, add_right, button, line, surface};

pub struct Row {
    permission: Permission,
    status: Retained<NSTextField>,
    allow: Retained<NSButton>,
}

pub struct Ivars {
    card: Retained<Card>,
    rows: OnceCell<[Row; 2]>,
    /// The line that replaces everything else when all is allowed.
    done: Retained<Card>,
    /// The two permissions.
    list: Retained<Card>,
    /// Shown when macOS still says no after the user was asked.
    help: Retained<Card>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "JhotpotAccess"]
    /// Owns the card and handles its buttons.
    pub struct Access;

    unsafe impl NSObjectProtocol for Access {}

    // Button actions, all with the standard signature. The window looks at the permissions every
    // second, so there is nothing to update here.
    impl Access {
        #[unsafe(method(allow:))]
        fn allow(&self, button: &NSButton) {
            // The tag is the index of the row.
            self.rows()[button.tag() as usize].permission.ask();
        }

        #[unsafe(method(startOver:))]
        fn start_over(&self, _: Option<&AnyObject>) {
            for permission in Permission::ALL.into_iter().filter(|p| p.refused()) {
                if let Err(message) = permission.reset() {
                    show_error(self.mtm(), "The permission could not be reset", &message);
                }
            }
        }

        #[unsafe(method(reopen:))]
        fn reopen(&self, _: Option<&AnyObject>) {
            reopen_app(self.mtm());
        }
    }
);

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

impl Access {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let clear =
            |height| Card::new(mtm, CGSize::new(INNER, height), &NSColor::clearColor(), 0.0);
        let this = Self::alloc(mtm).set_ivars(Ivars {
            card: Card::new(mtm, CGSize::new(INNER, SHORT), &surface(), 12.0),
            rows: OnceCell::new(),
            done: clear(SHORT),
            list: clear(2.0 * TALL),
            help: clear(SHORT),
        });
        // SAFETY: the designated initializer of NSObject.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        let Ivars {
            card,
            done,
            list,
            help,
            ..
        } = this.ivars();
        let text = NSColor::labelColor();
        let allowed = |text_: &str| look::label(mtm, text_, 13.0, look::semibold(), &text);

        Rows::new(done.clone()).add("Permissions", "", &allowed("✓ All allowed"));

        let mut rows = Rows::new(list.clone());
        let mut row = |index: usize, permission, about| {
            let allow = button(mtm, "Allow…", &this, sel!(allow:));
            allow.setTag(index as isize);
            let top = rows.height();
            rows.add(Permission::name(permission), about, &allow);
            let status = allowed("✓ Allowed");
            add_right(list, &status, top + TALL / 2.0);
            Row {
                permission,
                status,
                allow,
            }
        };
        let rows = [
            row(
                0,
                Permission::ScreenRecording,
                "To take pictures. Jhotpot does not record sound.",
            ),
            row(
                1,
                Permission::Accessibility,
                "To scroll entire pages, and to hide browser tabs.",
            ),
        ];
        let _ = this.ivars().rows.set(rows);

        let again = button(mtm, "Start Over", &this, sel!(startOver:));
        let tip = "Makes macOS forget its answer for Jhotpot and ask again";
        again.setToolTip(Some(&NSString::from_str(tip)));
        let mut rows = Rows::new(help.clone());
        rows.add("Already switched on?", "", &again);
        let reopen = button(mtm, "Reopen Jhotpot", &this, sel!(reopen:));
        let tip = "Screen Recording only takes effect after that";
        reopen.setToolTip(Some(&NSString::from_str(tip)));
        let x = again.frame().origin.x - reopen.frame().size.width - 6.0;
        help.add(&reopen, x, again.frame().origin.y);

        card.add(done, 0.0, 0.0);
        card.add(list, 0.0, 0.0);
        card.add(help, 0.0, 2.0 * TALL);
        help.addSubview(&line(mtm, 0.0));
        this.refresh();
        this
    }

    pub fn card(&self) -> &Card {
        &self.ivars().card
    }

    fn rows(&self) -> &[Row] {
        self.ivars().rows.get().map_or(&[], |rows| rows)
    }

    /// Looks at the permissions and shows what there is to do. Returns whether the card has another
    /// height now.
    pub fn refresh(&self) -> bool {
        for row in self.rows() {
            let granted = row.permission.granted();
            row.status.setHidden(!granted);
            row.allow.setHidden(granted);
        }
        let missing = Permission::first_missing().is_some();
        let refused = Permission::ALL.into_iter().any(Permission::refused);
        self.show(missing, refused)
    }

    fn show(&self, missing: bool, refused: bool) -> bool {
        let Ivars {
            card,
            done,
            list,
            help,
            ..
        } = self.ivars();
        done.setHidden(missing);
        list.setHidden(!missing);
        help.setHidden(!refused);
        let height = match (missing, refused) {
            (false, _) => SHORT,
            (true, false) => 2.0 * TALL,
            (true, true) => 2.0 * TALL + SHORT,
        };
        let changed = card.frame().size.height != height;
        card.setFrameSize(CGSize::new(INNER, height));
        card.setNeedsDisplay(true);
        changed
    }
}

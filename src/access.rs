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
use crate::sheet::{INNER, Rows, SHORT, TALL, add_right, button, surface};

pub struct Row {
    permission: Permission,
    about: Retained<NSTextField>,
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
    /// For Screen Recording, in place of its Allow button once the user was asked: only a new
    /// process gets that permission, so this one cannot see that it was given.
    reopen: OnceCell<Retained<NSButton>>,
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
            reopen: OnceCell::new(),
        });
        // SAFETY: the designated initializer of NSObject.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        let Ivars {
            card, done, list, ..
        } = this.ivars();
        let text = NSColor::labelColor();
        let allowed = |text_: &str| look::label(mtm, text_, 13.0, look::semibold(), &text);

        Rows::new(done.clone()).add("Permissions", "", &allowed("✓ All allowed"));

        let mut rows = Rows::new(list.clone());
        let mut row = |index: usize, permission, about| {
            let allow = button(mtm, "Allow…", &this, sel!(allow:));
            allow.setTag(index as isize);
            let top = rows.height();
            let about = rows.add(Permission::name(permission), about, &allow);
            let status = allowed("✓ Allowed");
            add_right(list, &status, top + TALL / 2.0);
            Row {
                permission,
                about,
                status,
                allow,
            }
        };
        let rows = [
            row(0, Permission::ScreenRecording, FOR_PICTURES),
            row(
                1,
                Permission::Accessibility,
                "To scroll entire pages, and to hide browser tabs.",
            ),
        ];
        let _ = this.ivars().rows.set(rows);
        let reopen = button(mtm, "Reopen Jhotpot", &this, sel!(reopen:));
        add_right(list, &reopen, TALL / 2.0);
        let _ = this.ivars().reopen.set(reopen);

        card.add(done, 0.0, 0.0);
        card.add(list, 0.0, 0.0);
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
        self.show(Permission::ALL.map(|p| (p.granted(), p.asked())))
    }

    /// `state` says for each permission whether it is granted, and whether the user was asked.
    fn show(&self, state: [(bool, bool); 2]) -> bool {
        for (row, (granted, asked)) in self.rows().iter().zip(state) {
            row.status.setHidden(!granted);
            let mut allow = !granted;
            if row.permission == Permission::ScreenRecording {
                let reopen = !granted && asked;
                allow &= !reopen;
                if let Some(button) = self.ivars().reopen.get() {
                    button.setHidden(!reopen);
                }
                let about = if reopen { TURNED_ON } else { FOR_PICTURES };
                row.about.setStringValue(&NSString::from_str(about));
            }
            row.allow.setHidden(!allow);
        }
        let Ivars {
            card, done, list, ..
        } = self.ivars();
        let all = state.iter().all(|(granted, _)| *granted);
        done.setHidden(!all);
        list.setHidden(all);
        let height = if all { SHORT } else { 2.0 * TALL };
        let changed = card.frame().size.height != height;
        card.setFrameSize(CGSize::new(INNER, height));
        card.setNeedsDisplay(true);
        changed
    }
}

const FOR_PICTURES: &str = "To take pictures. Jhotpot does not record sound.";
const TURNED_ON: &str = "Turned it on? Reopen Jhotpot to finish.";

//! The About window: what this is, which version, and where to read more.

use std::cell::OnceCell;

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSButton, NSColor, NSWindow, NSWorkspace};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSObject, NSObjectProtocol, NSString, NSURL, ns_string};

use crate::look::Card;
use crate::permissions::{activate, show_error};
use crate::sheet::{MARGIN, Rows, WIDTH, button, card, heading, window as sheet_window};

struct Link {
    name: &'static str,
    about: &'static str,
    button: &'static str,
    address: &'static str,
}

/// Opened in the browser. Jhotpot itself never uses the network.
const LINKS: [Link; 4] = [
    Link {
        name: "Privacy",
        about: "Jhotpot collects nothing and sends nothing.",
        button: "Privacy Policy",
        address: "https://jhotpot-app.vercel.app/privacy",
    },
    Link {
        name: "Website",
        about: "See how pages are joined.",
        button: "Visit",
        address: "https://jhotpot-app.vercel.app",
    },
    Link {
        name: "Source code",
        about: "Open source, under the MIT license.",
        button: "View on GitHub",
        address: env!("CARGO_PKG_REPOSITORY"),
    },
    Link {
        name: "Something wrong?",
        about: "Tell what happened. It helps to fix it.",
        button: "Report a Problem",
        address: concat!(env!("CARGO_PKG_REPOSITORY"), "/issues"),
    },
];

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "JhotpotAbout"]
    /// Handles the buttons.
    struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    impl Controller {
        /// The tag of the button is the index of its link.
        #[unsafe(method(openLink:))]
        fn open_link(&self, button: &NSButton) {
            let Some(link) = LINKS.get(button.tag() as usize) else {
                return;
            };
            let url = NSURL::URLWithString(&NSString::from_str(link.address));
            if !url.is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url)) {
                show_error(self.mtm(), "The page could not be opened", link.address);
            }
        }
    }
);

thread_local! {
    /// Created when first opened, then kept.
    static WINDOW: OnceCell<(Retained<NSWindow>, Retained<Controller>)> =
        const { OnceCell::new() };
}

pub fn show(mtm: MainThreadMarker) {
    let window = WINDOW.with(|w| w.get_or_init(|| build(mtm)).0.clone());
    activate(mtm);
    window.makeKeyAndOrderFront(None);
}

/// The window, if it was ever opened.
pub fn window() -> Option<Retained<NSWindow>> {
    WINDOW.with(|w| w.get().map(|(window, _)| window.clone()))
}

fn build(mtm: MainThreadMarker) -> (Retained<NSWindow>, Retained<Controller>) {
    let controller = Controller::alloc(mtm).set_ivars(());
    // SAFETY: the designated initializer of NSObject.
    let controller: Retained<Controller> = unsafe { msg_send![super(controller), init] };

    let heading = heading(
        mtm,
        "Jhotpot",
        concat!(
            "Version ",
            env!("CARGO_PKG_VERSION"),
            "\nScreenshots of windows, selections and entire pages.\nJhotpot is Bengali for \u{201c}quickly\u{201d}.",
        ),
    );
    let links = card(mtm, LINKS.len(), 0);
    let mut rows = Rows::new(links.clone());
    for (i, link) in LINKS.iter().enumerate() {
        let button = button(mtm, link.button, &controller, sel!(openLink:));
        button.setTag(i as isize);
        rows.add(link.name, link.about, &button);
    }

    let top = heading.frame().size.height;
    let size = CGSize::new(WIDTH, top + links.frame().size.height + MARGIN);
    let page = Card::new(mtm, size, &NSColor::windowBackgroundColor(), 0.0);
    page.add(&heading, MARGIN, 0.0);
    page.add(&links, MARGIN, top);
    let window = sheet_window(mtm, ns_string!("About Jhotpot"), size);
    window.setContentView(Some(&page));
    window.center();
    (window, controller)
}

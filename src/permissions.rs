//! Privacy permissions and the alerts that explain them.

use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSApplication, NSWorkspace,
};
use objc2_application_services::{
    AXIsProcessTrusted, AXIsProcessTrustedWithOptions, kAXTrustedCheckOptionPrompt,
};
use objc2_core_foundation::{CFBoolean, CFDictionary};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_foundation::{NSString, NSURL, NSUserDefaults, ns_string};

#[derive(Clone, Copy)]
pub enum Permission {
    ScreenRecording,
    Accessibility,
}

impl Permission {
    fn granted(self) -> bool {
        match self {
            Self::ScreenRecording => CGPreflightScreenCaptureAccess(),
            // SAFETY: no arguments, no preconditions.
            Self::Accessibility => unsafe { AXIsProcessTrusted() },
        }
    }

    /// Asks macOS. This also adds Jhotpot to the list in System Settings. macOS shows its own
    /// prompt only when the user has not answered before.
    fn request(self) {
        match self {
            Self::ScreenRecording => {
                CGRequestScreenCaptureAccess();
            }
            Self::Accessibility => {
                // SAFETY: the key is a constant that is valid for the life of the process, and
                // the dictionary has the documented key and value types.
                unsafe {
                    let options = CFDictionary::from_slices(
                        &[kAXTrustedCheckOptionPrompt],
                        &[CFBoolean::new(true)],
                    );
                    AXIsProcessTrustedWithOptions(Some(options.as_opaque()));
                }
            }
        }
    }

    /// Checks the permission right before it is needed. If it is missing, the user sees either
    /// the macOS prompt (first time) or our own alert, and `false` is returned.
    pub fn ensure(self, mtm: MainThreadMarker) -> bool {
        if self.granted() {
            return true;
        }
        let asked_key = match self {
            Self::ScreenRecording => ns_string!("askedScreenRecording"),
            Self::Accessibility => ns_string!("askedAccessibility"),
        };
        let defaults = NSUserDefaults::standardUserDefaults();
        let asked = defaults.boolForKey(asked_key);
        self.request();
        if asked {
            self.explain(mtm);
        } else {
            defaults.setBool_forKey(true, asked_key);
        }
        false
    }

    /// Alert with a button that opens the right pane of System Settings.
    pub fn explain(self, mtm: MainThreadMarker) {
        let (title, text, pane) = match self {
            Self::ScreenRecording => (
                "Jhotpot needs Screen Recording access",
                "Turn on Jhotpot under Privacy & Security > Screen & System Audio Recording, \
                 then quit and reopen Jhotpot.",
                "Privacy_ScreenCapture",
            ),
            Self::Accessibility => (
                "Jhotpot needs Accessibility access",
                "It is used to find and scroll the page when you capture an entire page, and to hide \
                 browser tabs if you chose that in Settings. Turn on Jhotpot under Privacy & \
                 Security > Accessibility, then try again.",
                "Privacy_Accessibility",
            ),
        };
        let alert = make_alert(mtm, title, text);
        alert.addButtonWithTitle(ns_string!("Open System Settings"));
        alert.addButtonWithTitle(ns_string!("Cancel"));
        if alert.runModal() == NSAlertFirstButtonReturn {
            let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
            if let Some(url) = NSURL::URLWithString(&NSString::from_str(&url)) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }
    }
}

fn make_alert(mtm: MainThreadMarker, title: &str, text: &str) -> objc2::rc::Retained<NSAlert> {
    activate(mtm);
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(text));
    alert
}

/// Asks a question. `action` is the button that agrees; Cancel is the default.
pub fn confirm(mtm: MainThreadMarker, title: &str, text: &str, action: &str) -> bool {
    let alert = make_alert(mtm, title, text);
    alert.addButtonWithTitle(ns_string!("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str(action));
    alert.runModal() == NSAlertSecondButtonReturn
}

pub fn show_error(mtm: MainThreadMarker, title: &str, text: &str) {
    make_alert(mtm, title, text).runModal();
}

/// Brings the app to the front so its window gets the keyboard.
pub fn activate(mtm: MainThreadMarker) {
    // `activate` is only a polite request since macOS 14 and is ignored for an app without a
    // Dock icon that was triggered by a hotkey, so the older call is still needed.
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
}

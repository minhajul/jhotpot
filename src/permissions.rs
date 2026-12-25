//! Privacy permissions, and alerts.

use std::process::Command;

use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSAlertSecondButtonReturn, NSApplication, NSWorkspace};
use objc2_application_services::{
    AXIsProcessTrusted, AXIsProcessTrustedWithOptions, kAXTrustedCheckOptionPrompt,
};
use objc2_core_foundation::{CFBoolean, CFDictionary};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_foundation::{NSString, NSURL, NSUserDefaults, ns_string};

use crate::settings;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    ScreenRecording,
    Accessibility,
}

impl Permission {
    pub const ALL: [Self; 2] = [Self::ScreenRecording, Self::Accessibility];

    pub fn name(self) -> &'static str {
        match self {
            Self::ScreenRecording => "Screen Recording",
            Self::Accessibility => "Accessibility",
        }
    }

    pub fn first_missing() -> Option<Self> {
        Self::ALL.into_iter().find(|p| !p.granted())
    }

    /// Still missing although the user was asked.
    pub fn refused(self) -> bool {
        self.asked() && !self.granted()
    }

    pub fn granted(self) -> bool {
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

    fn asked_key(self) -> &'static NSString {
        match self {
            Self::ScreenRecording => ns_string!("askedScreenRecording"),
            Self::Accessibility => ns_string!("askedAccessibility"),
        }
    }

    /// Whether the user was asked before.
    fn asked(self) -> bool {
        NSUserDefaults::standardUserDefaults().boolForKey(self.asked_key())
    }

    /// Checks the permission right before it is needed. If it is missing, this opens the settings,
    /// where it can be allowed, and returns `false`.
    pub fn ensure(self, mtm: MainThreadMarker) -> bool {
        let granted = self.granted();
        if !granted {
            settings::show(mtm);
        }
        granted
    }

    /// Lets the user decide: in the prompt from macOS the first time, in System Settings later,
    /// because the prompt does not come back.
    pub fn ask(self) {
        let asked = self.asked();
        NSUserDefaults::standardUserDefaults().setBool_forKey(true, self.asked_key());
        self.request();
        if asked {
            let pane = match self {
                Self::ScreenRecording => "Privacy_ScreenCapture",
                Self::Accessibility => "Privacy_Accessibility",
            };
            let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
            if let Some(url) = NSURL::URLWithString(&NSString::from_str(&url)) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }
    }

    /// Makes macOS forget its answer for Jhotpot, and only for Jhotpot. After an update that is
    /// signed differently, the old answer no longer counts but still shows as allowed.
    pub fn reset(self) -> Result<(), String> {
        let service = match self {
            Self::ScreenRecording => "ScreenCapture",
            Self::Accessibility => "Accessibility",
        };
        let output = Command::new("/usr/bin/tccutil")
            .args(["reset", service, "com.jhotpot.app"])
            .output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned());
        }
        NSUserDefaults::standardUserDefaults().setBool_forKey(false, self.asked_key());
        Ok(())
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

//! Privacy permissions, and alerts.

use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSAlertSecondButtonReturn, NSApplication, NSWorkspace};
use objc2_application_services::{
    AXIsProcessTrusted, AXIsProcessTrustedWithOptions, kAXTrustedCheckOptionPrompt,
};
use objc2_core_foundation::{CFBoolean, CFDictionary};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_foundation::{NSString, NSURL, ns_string};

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

    fn asked_flag(self) -> &'static AtomicBool {
        static ASKED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
        &ASKED[self as usize]
    }

    /// Whether the user was asked since Jhotpot was opened.
    pub fn asked(self) -> bool {
        self.asked_flag().load(Ordering::Relaxed)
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

    /// Asks the user, with the prompt from macOS.
    pub fn ask(self) {
        if self.asked_flag().swap(true, Ordering::Relaxed) {
            // The prompt comes only once. The switch is in System Settings.
            return self.open_system_settings();
        }
        // An answer from before does not count any more if the app is signed differently now, but
        // it looks switched on and keeps macOS from asking again.
        self.forget();
        self.request();
    }

    fn open_system_settings(self) {
        let pane = match self {
            Self::ScreenRecording => "Privacy_ScreenCapture",
            Self::Accessibility => "Privacy_Accessibility",
        };
        let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
        if let Some(url) = NSURL::URLWithString(&NSString::from_str(&url)) {
            NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }

    /// Makes macOS forget its answer for Jhotpot, and only for Jhotpot. Only call it when the
    /// permission is missing. If it fails, there was nothing to forget or the user has to use
    /// System Settings, which is where asking leads then.
    fn forget(self) {
        let service = match self {
            Self::ScreenRecording => "ScreenCapture",
            Self::Accessibility => "Accessibility",
        };
        let _ = Command::new("/usr/bin/tccutil")
            .args(["reset", service, "com.jhotpot.app"])
            .output();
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

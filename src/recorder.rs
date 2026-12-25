//! A button that shows a shortcut. Click it and press other keys to change it.

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBeep, NSBezelStyle, NSButton, NSEvent, NSEventModifierFlags, NSTextField,
    NSWindowDidResignKeyNotification,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSString, ns_string};

use crate::hotkeys::{self, Action, Shortcut};

/// The explanation while nothing is being changed.
pub const HINT: &str = "Click one, then press the new keys.";
const RECORDING: &str = "Esc keeps the old one, Delete turns it off.";

pub struct RecorderIvars {
    action: &'static Action,
    recording: Cell<bool>,
    /// Shows what to do and what is wrong.
    message: Retained<NSTextField>,
}

define_class!(
    // SAFETY: NSButton allows subclassing, and there is no Drop.
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RecorderIvars]
    #[name = "JhotpotRecorder"]
    pub struct Recorder;

    unsafe impl NSObjectProtocol for Recorder {}

    // The signatures match those of NSButton and NSResponder, or are standard for actions and
    // notifications.
    impl Recorder {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(record:))]
        fn record(&self, _: Option<&AnyObject>) {
            if self.ivars().recording.get() {
                self.stop();
            } else {
                self.start();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if self.ivars().recording.get() {
                return self.take(event);
            }
            // SAFETY: the method of the superclass, with the same argument.
            unsafe { msg_send![super(self), keyDown: event] }
        }

        // Combinations with Cmd come here, before any menu gets them.
        #[unsafe(method(performKeyEquivalent:))]
        fn key_equivalent(&self, event: &NSEvent) -> bool {
            let recording = self.ivars().recording.get();
            if recording {
                self.take(event);
            }
            // SAFETY: the method of the superclass, with the same argument.
            recording || unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            self.stop();
            true
        }

        /// The window was closed or another one is active. Without this, the shortcuts would stay off.
        #[unsafe(method(windowLeft:))]
        fn window_left(&self, _: &NSNotification) {
            self.stop();
        }
    }
);

impl Recorder {
    pub fn new(
        mtm: MainThreadMarker,
        action: &'static Action,
        message: &NSTextField,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RecorderIvars {
            action,
            recording: Cell::new(false),
            message: message.into(),
        });
        let frame = CGRect::new(CGPoint::ZERO, CGSize::new(124.0, 24.0));
        // SAFETY: the designated initializer of NSButton.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setBezelStyle(NSBezelStyle::Push);
        this.setToolTip(Some(ns_string!("Click, then press the new keys")));
        // SAFETY: the button implements the action itself.
        unsafe {
            this.setTarget(Some(&this));
            this.setAction(Some(sel!(record:)));
        }
        this.refresh();
        this
    }

    /// Shows the shortcut that is stored.
    pub fn refresh(&self) {
        let shortcut = Shortcut::load(self.ivars().action);
        let title = shortcut.map_or("Off".to_string(), |shortcut| shortcut.to_string());
        self.setTitle(&NSString::from_str(&title));
    }

    fn say(&self, text: &str) {
        let message = &self.ivars().message;
        message.setStringValue(&NSString::from_str(text));
    }

    fn start(&self) {
        let Some(window) = self.window() else { return };
        // This also ends another one that is recording.
        window.makeFirstResponder(Some(self));
        self.ivars().recording.set(true);
        // The current ones would start a capture instead of getting here.
        crate::pause_shortcuts();
        self.setTitle(ns_string!("Press keys…"));
        self.say(RECORDING);
        // SAFETY: the button implements `windowLeft:`. The center does not keep a strong reference
        // and forgets the button when it is gone.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                self,
                sel!(windowLeft:),
                Some(NSWindowDidResignKeyNotification),
                Some(&window),
            );
        }
    }

    fn stop(&self) {
        if !self.ivars().recording.replace(false) {
            return;
        }
        // SAFETY: the button is a valid observer.
        unsafe { NSNotificationCenter::defaultCenter().removeObserver(self) };
        crate::use_shortcuts();
        self.refresh();
        self.say(HINT);
    }

    /// The user has pressed something while recording.
    fn take(&self, event: &NSEvent) {
        let action = self.ivars().action;
        let modifiers = hotkeys::modifiers(event.modifierFlags());
        let new = match (modifiers, event.keyCode()) {
            (0, 53) => return self.done(),
            (0, 51 | 117) => None,
            (_, code) => {
                let text =
                    |key: Option<Retained<NSString>>| key.map_or(String::new(), |k| k.to_string());
                let key = text(event.charactersIgnoringModifiers());
                // That still has Shift in it, such as `!` for 1. Only for keys that type nothing,
                // such as F1, it is the one to use.
                let special = key.starts_with(|c| ('\u{f700}'..'\u{f900}').contains(&c));
                let plain =
                    text(event.charactersByApplyingModifiers(NSEventModifierFlags::empty()));
                let key = if special || plain.is_empty() {
                    key
                } else {
                    plain
                };
                Some(Shortcut::new(code as u32, modifiers, &key))
            }
        };
        if let Some(Err(problem)) = new.as_ref().map(|new| new.check(action)) {
            NSBeep();
            return self.say(&problem);
        }
        Shortcut::store(new.as_ref(), action);
        self.done();
    }

    fn done(&self) {
        self.stop();
        if let Some(window) = self.window() {
            window.makeFirstResponder(None);
        }
    }
}

//! Global shortcuts through Carbon's `RegisterEventHotKey`, which needs no permission and no
//! polling. The binding crates do not cover Carbon, so the few functions needed are declared here.

use std::ffi::c_void;
use std::fmt::{self, Write};
use std::ptr::{self, NonNull};
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2_app_kit::NSEventModifierFlags;
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_foundation::{NSString, NSUserDefaults};

use crate::settings::store_text;

const COMMAND: u32 = 1 << 8;
const SHIFT: u32 = 1 << 9;
const OPTION: u32 = 1 << 11;
const CONTROL: u32 = 1 << 12;
/// In the order in which macOS shows them.
const MODIFIERS: [(u32, NSEventModifierFlags, char); 4] = [
    (CONTROL, NSEventModifierFlags::Control, '⌃'),
    (OPTION, NSEventModifierFlags::Option, '⌥'),
    (SHIFT, NSEventModifierFlags::Shift, '⇧'),
    (COMMAND, NSEventModifierFlags::Command, '⌘'),
];

/// Something that a shortcut can start.
pub struct Action {
    pub id: u32,
    pub name: &'static str,
    /// Of its symbol in the menu.
    pub image: &'static str,
    /// Key code, modifiers and key. Key codes are the `kVK_*` values from Carbon's `Events.h`.
    default: (u32, u32, &'static str),
}

pub const PAGE: Action = Action {
    id: 1,
    name: "Entire Page",
    image: "arrow.up.and.down.text.horizontal",
    default: (0x12, SHIFT | COMMAND, "1"),
};
pub const WINDOW: Action = Action {
    id: 2,
    name: "Window",
    image: "macwindow",
    default: (0x13, SHIFT | COMMAND, "2"),
};
pub const SELECTION: Action = Action {
    id: 3,
    name: "Selection",
    image: "rectangle.dashed",
    default: (0x16, SHIFT | COMMAND, "6"),
};
pub const ACTIONS: [&Action; 3] = [&PAGE, &WINDOW, &SELECTION];

/// Not one of the actions, whose numbers go up from 1.
pub const ESCAPE_ID: u32 = 0;
pub const ESCAPE_KEY: u32 = 0x35;
/// Backwards and forwards.
pub const DELETE_KEYS: [u32; 2] = [0x33, 0x75];

/// A key with its modifiers.
#[derive(Clone, Debug)]
pub struct Shortcut {
    key_code: u32,
    modifiers: u32,
    /// What the key types on its own, for the menu.
    pub key: String,
}

impl PartialEq for Shortcut {
    fn eq(&self, other: &Self) -> bool {
        (self.key_code, self.modifiers) == (other.key_code, other.modifiers)
    }
}

/// Carbon's form of the modifiers.
pub fn modifiers(flags: NSEventModifierFlags) -> u32 {
    let held = MODIFIERS
        .iter()
        .filter(|(_, flag, _)| flags.contains(*flag));
    held.map(|(bit, ..)| bit).sum()
}

impl Shortcut {
    pub fn new(key_code: u32, modifiers: u32, key: &str) -> Self {
        Self {
            key_code,
            modifiers,
            key: key.to_lowercase(),
        }
    }

    fn default_for(action: &Action) -> Self {
        let (key_code, modifiers, key) = action.default;
        Self::new(key_code, modifiers, key)
    }

    /// The shortcut the user has chosen, or the usual one. `None` if it is turned off.
    pub fn load(action: &Action) -> Option<Self> {
        let stored = NSUserDefaults::standardUserDefaults().stringForKey(&stored_as(action));
        Self::from_stored(stored.map(|text| text.to_string()).as_deref(), action)
    }

    fn from_stored(text: Option<&str>, action: &Action) -> Option<Self> {
        if text == Some(OFF) {
            return None;
        }
        let parse = |text: &str| {
            let mut parts = text.splitn(3, ' ');
            let mut number = || parts.next()?.parse().ok();
            let (key_code, modifiers) = (number()?, number()?);
            Some(Self::new(key_code, modifiers, parts.next()?))
        };
        Some(text.and_then(parse).unwrap_or(Self::default_for(action)))
    }

    fn to_stored(&self) -> String {
        format!("{} {} {}", self.key_code, self.modifiers, self.key)
    }

    /// `None` turns it off.
    pub fn store(shortcut: Option<&Self>, action: &Action) {
        let text = shortcut.map_or(OFF.to_string(), Self::to_stored);
        store_text(&stored_as(action), &text);
    }

    pub fn flags(&self) -> NSEventModifierFlags {
        let used = MODIFIERS
            .iter()
            .filter(|(bit, ..)| self.modifiers & bit != 0);
        used.fold(NSEventModifierFlags::empty(), |all, (_, flag, _)| {
            all | *flag
        })
    }

    /// Whether it can be used for an action. If not, says why in a few words. Call it while no
    /// shortcuts are registered.
    pub fn check(&self, action: &Action) -> Result<(), String> {
        if !self.is_unusual() {
            return Err("Hold two of ⌃ ⌥ ⇧ ⌘, one of them ⌃ or ⌘.".into());
        }
        let same = |other: &&&Action| {
            other.id != action.id && Self::load(other).is_some_and(|other| other == *self)
        };
        if let Some(other) = ACTIONS.iter().find(same) {
            return Err(format!("{self} is already used for {}.", other.name));
        }
        // Shift+Cmd+6 is in the list of macOS for Macs with a Touch Bar. The usual ones are fine.
        let usual = ACTIONS.iter().any(|a| *self == Self::default_for(a));
        if !usual && used_by_macos().contains(&(self.key_code, self.modifiers)) {
            return Err(format!("macOS already uses {self}."));
        }
        match HotKey::register(action.id, self) {
            Some(_) => Ok(()),
            None => Err(format!("{self} cannot be used.")),
        }
    }

    /// Whether apps can do without it. Taking Cmd+C away from all of them would be bad.
    fn is_unusual(&self) -> bool {
        let function_key = matches!(self.key.chars().next(), Some('\u{f704}'..='\u{f726}'));
        let several = self.modifiers.count_ones() >= 2 && self.modifiers & (COMMAND | CONTROL) != 0;
        !self.key.is_empty() && (function_key || several)
    }
}

/// The way macOS shows it, such as `⇧⌘1`.
impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for (bit, _, symbol) in MODIFIERS {
            if self.modifiers & bit != 0 {
                f.write_char(symbol)?;
            }
        }
        // AppKit has characters of its own for keys that type nothing.
        let name = match self.key.chars().next().unwrap_or_default() {
            ' ' => "Space",
            '\r' | '\u{3}' => "↩",
            '\t' => "⇥",
            '\u{1b}' => "⎋",
            '\u{8}' | '\u{7f}' => "⌫",
            '\u{f728}' => "⌦",
            '\u{f700}' => "↑",
            '\u{f701}' => "↓",
            '\u{f702}' => "←",
            '\u{f703}' => "→",
            '\u{f729}' => "↖",
            '\u{f72b}' => "↘",
            '\u{f72c}' => "⇞",
            '\u{f72d}' => "⇟",
            key @ '\u{f704}'..='\u{f726}' => return write!(f, "F{}", key as u32 - 0xf703),
            _ => return f.write_str(&self.key.to_uppercase()),
        };
        f.write_str(name)
    }
}

const OFF: &str = "off";

fn stored_as(action: &Action) -> Retained<NSString> {
    NSString::from_str(&format!("shortcut{}", action.id))
}

/// Goes back to the usual shortcuts.
pub fn reset() {
    for action in ACTIONS {
        NSUserDefaults::standardUserDefaults().removeObjectForKey(&stored_as(action));
    }
}

/// Key codes and modifiers that are turned on in the keyboard settings of the Mac, such as those
/// for its own screenshots. Registering them works, but nothing would arrive.
fn used_by_macos() -> Vec<(u32, u32)> {
    let mut list = ptr::null();
    // SAFETY: a valid out pointer. The array is ours to release.
    let list = unsafe {
        if CopySymbolicHotKeys(&mut list) != 0 {
            return Vec::new();
        }
        NonNull::new(list.cast_mut()).map(|list| CFRetained::from_raw(list))
    };
    let Some(list) = list else { return Vec::new() };
    // SAFETY: documented to hold dictionaries with these keys.
    let list =
        unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary<CFString, CFType>>>(list) };
    let used = |entry: CFRetained<CFDictionary<CFString, CFType>>| {
        let get = |key: &str| entry.get(&CFString::from_str(key));
        let number = |key| get(key)?.downcast::<CFNumber>().ok()?.as_i64();
        let on = get("kHISymbolicHotKeyEnabled")?
            .downcast::<CFBoolean>()
            .ok()?;
        let modifiers = number("kHISymbolicHotKeyModifiers")? as u32;
        let all = MODIFIERS.iter().map(|(bit, ..)| bit).sum::<u32>();
        on.as_bool()
            .then_some((number("kHISymbolicHotKeyCode")? as u32, modifiers & all))
    };
    list.iter().filter_map(used).collect()
}

const SIGNATURE: u32 = u32::from_be_bytes(*b"JHOT");
const EVENT_CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
const EVENT_HOT_KEY_PRESSED: u32 = 5;
const PARAM_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
const TYPE_HOT_KEY_ID: u32 = u32::from_be_bytes(*b"hkid");

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

type EventHandler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: EventHandler,
        type_count: usize,
        types: *const EventTypeSpec,
        user_data: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        key_code: u32,
        modifiers: u32,
        id: EventHotKeyId,
        target: *mut c_void,
        options: u32,
        out: *mut *mut c_void,
    ) -> i32;
    fn CopySymbolicHotKeys(out: *mut *const CFArray) -> i32;
    fn UnregisterEventHotKey(hot_key: *mut c_void) -> i32;
    fn GetEventParameter(
        event: *mut c_void,
        name: u32,
        kind: u32,
        out_kind: *mut u32,
        size: usize,
        out_size: *mut usize,
        data: *mut c_void,
    ) -> i32;
}

static ON_PRESS: OnceLock<fn(u32)> = OnceLock::new();

extern "C" fn handle_event(_: *mut c_void, event: *mut c_void, _: *mut c_void) -> i32 {
    let mut id = EventHotKeyId::default();
    // SAFETY: `event` is valid during the callback, and `id` has the size and layout that
    // `typeEventHotKeyID` writes.
    let status = unsafe {
        GetEventParameter(
            event,
            PARAM_DIRECT_OBJECT,
            TYPE_HOT_KEY_ID,
            ptr::null_mut(),
            size_of::<EventHotKeyId>(),
            ptr::null_mut(),
            (&raw mut id).cast(),
        )
    };
    if status == 0
        && id.signature == SIGNATURE
        && let Some(on_press) = ON_PRESS.get()
    {
        on_press(id.id);
    }
    status
}

/// Installs the handler that receives the id of every pressed shortcut, on the main thread.
/// Returns whether that worked.
pub fn install(on_press: fn(u32)) -> bool {
    if ON_PRESS.set(on_press).is_err() {
        return true;
    }
    let spec = EventTypeSpec {
        class: EVENT_CLASS_KEYBOARD,
        kind: EVENT_HOT_KEY_PRESSED,
    };
    // SAFETY: the handler is a static function and Carbon copies `spec`.
    unsafe {
        InstallEventHandler(
            GetApplicationEventTarget(),
            handle_event,
            1,
            &spec,
            ptr::null_mut(),
            ptr::null_mut(),
        ) == 0
    }
}

/// A registered shortcut; dropping it unregisters it.
pub struct HotKey(*mut c_void);

impl HotKey {
    /// `None` if the shortcut could not be registered, for example because it is taken.
    pub fn register(id: u32, shortcut: &Shortcut) -> Option<Self> {
        let id = EventHotKeyId {
            signature: SIGNATURE,
            id,
        };
        let mut hot_key = ptr::null_mut();
        // SAFETY: plain values and a valid out pointer.
        let status = unsafe {
            RegisterEventHotKey(
                shortcut.key_code,
                shortcut.modifiers,
                id,
                GetApplicationEventTarget(),
                0,
                &mut hot_key,
            )
        };
        (status == 0 && !hot_key.is_null()).then_some(Self(hot_key))
    }
}

impl Drop for HotKey {
    fn drop(&mut self) {
        // SAFETY: the reference came from `RegisterEventHotKey` and is released only here.
        unsafe { UnregisterEventHotKey(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_like_in_a_menu() {
        let text = |modifiers, key| Shortcut::new(0, modifiers, key).to_string();
        assert_eq!(text(SHIFT | COMMAND, "1"), "⇧⌘1");
        assert_eq!(text(COMMAND | OPTION | CONTROL | SHIFT, "é"), "⌃⌥⇧⌘É");
        assert_eq!(text(CONTROL | OPTION, " "), "⌃⌥Space");
        assert_eq!(text(0, "\u{f704}"), "F1");
        assert_eq!(text(0, "\u{f70f}"), "F12");
        assert_eq!(text(CONTROL | COMMAND, "\u{f702}"), "⌃⌘←");
    }

    #[test]
    fn survives_being_stored() {
        for key in ["k", " ", "\u{f705}", "ß"] {
            let shortcut = Shortcut::new(40, CONTROL | OPTION, key);
            let loaded = Shortcut::from_stored(Some(&shortcut.to_stored()), &PAGE).unwrap();
            assert_eq!((loaded.key.as_str(), &loaded), (key, &shortcut));
        }
        assert!(Shortcut::from_stored(Some(OFF), &PAGE).is_none());
        for broken in [None, Some(""), Some("1"), Some("x y z"), Some("1 -2 a")] {
            let shortcut = Shortcut::from_stored(broken, &WINDOW).unwrap();
            assert_eq!(shortcut.to_string(), "⇧⌘2");
        }
    }

    #[test]
    fn keeps_away_from_what_apps_use() {
        let fine = |modifiers, key| Shortcut::new(8, modifiers, key).is_unusual();
        assert!(fine(SHIFT | COMMAND, "c") && fine(CONTROL | OPTION, "c"));
        assert!(fine(0, "\u{f708}") && fine(COMMAND, "\u{f708}"));
        assert!(!fine(COMMAND, "c") && !fine(CONTROL, "c") && !fine(0, "c"));
        // Types a character.
        assert!(!fine(SHIFT | OPTION, "c") && !fine(SHIFT, "c"));
        assert!(!fine(SHIFT | COMMAND, ""));
    }

    #[test]
    fn modifiers_go_both_ways() {
        let shortcut = Shortcut::new(0, CONTROL | SHIFT, "a");
        assert_eq!(modifiers(shortcut.flags()), CONTROL | SHIFT);
        let more = shortcut.flags() | NSEventModifierFlags::CapsLock;
        assert_eq!(modifiers(more), CONTROL | SHIFT);
    }

    #[test]
    fn knows_what_macos_uses() {
        // Depends on the Mac, but the answers have to make sense.
        assert!(used_by_macos().iter().all(|&(code, _)| code <= 0xffff));
    }
}

//! Global shortcuts through Carbon's `RegisterEventHotKey`, which needs no permission and no
//! polling. The binding crates do not cover Carbon, so the few functions needed are declared here.

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;

/// Every shortcut in the app. Key codes are the `kVK_*` values from Carbon's `Events.h`.
pub const ENTIRE_PAGE: Shortcut = Shortcut::new(1, 0x12, SHIFT | COMMAND, "1");
pub const VISIBLE_PART: Shortcut = Shortcut::new(2, 0x13, SHIFT | COMMAND, "2");
pub const SELECTION: Shortcut = Shortcut::new(3, 0x16, SHIFT | COMMAND, "6");
/// Only registered while something can be cancelled.
pub const ESCAPE: Shortcut = Shortcut::new(4, 0x35, 0, "\u{1b}");

const COMMAND: u32 = 1 << 8;
const SHIFT: u32 = 1 << 9;

pub struct Shortcut {
    pub id: u32,
    pub key_code: u32,
    modifiers: u32,
    /// What the key types, for the menu.
    pub key: &'static str,
}

impl Shortcut {
    const fn new(id: u32, key_code: u32, modifiers: u32, key: &'static str) -> Self {
        Self {
            id,
            key_code,
            modifiers,
            key,
        }
    }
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
    pub fn register(shortcut: &Shortcut) -> Option<Self> {
        let id = EventHotKeyId {
            signature: SIGNATURE,
            id: shortcut.id,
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

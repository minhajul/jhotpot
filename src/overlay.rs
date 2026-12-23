//! The dimmed selection overlay and the small progress panel.

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBackingStoreType, NSButton, NSColor, NSCompositingOperation, NSCursor, NSEvent, NSFont,
    NSPanel, NSRectFillUsingOperation, NSScreen, NSScreenSaverWindowLevel, NSStatusWindowLevel,
    NSTextField, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowSharingType,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSNumber, NSString, ns_string};

use crate::hotkeys::ESCAPE;
use crate::on_main;
use crate::target::contains;

/// A rectangle the user dragged, in points from the top left.
#[derive(Clone, Copy)]
pub struct Selection {
    pub display: u32,
    /// Relative to the display.
    pub local: CGRect,
    /// In global coordinates.
    pub global: CGRect,
}

/// Called once with the selection, or `None` if cancelled.
type Finish = fn(MainThreadMarker, Option<Selection>);

struct OverlayIvars {
    display: u32,
    /// Top left of the screen in global top-left coordinates.
    origin: CGPoint,
    start: Cell<Option<CGPoint>>,
    rect: Cell<CGRect>,
    finish: Finish,
}

define_class!(
    // SAFETY: NSPanel has no subclassing requirements that matter here, and there is no Drop.
    #[unsafe(super(NSPanel, NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "JhotpotOverlayWindow"]
    struct OverlayWindow;

    impl OverlayWindow {
        // Borderless windows refuse the keyboard by default.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }
    }
);

define_class!(
    // SAFETY: NSView allows subclassing, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = OverlayIvars]
    #[name = "JhotpotOverlayView"]
    struct OverlayView;

    // The signatures below match those of NSView and NSResponder.
    impl OverlayView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            self.addCursorRect_cursor(self.bounds(), &NSCursor::crosshairCursor());
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: CGRect) {
            NSColor::colorWithWhite_alpha(0.0, 0.4).set();
            NSRectFillUsingOperation(self.bounds(), NSCompositingOperation::Copy);
            let rect = self.ivars().rect.get();
            if rect.is_empty() {
                return;
            }
            // A white frame around a clear hole.
            NSColor::whiteColor().set();
            let outer = CGRect::new(
                CGPoint::new(rect.origin.x - 1.0, rect.origin.y - 1.0),
                CGSize::new(rect.size.width + 2.0, rect.size.height + 2.0),
            );
            NSRectFillUsingOperation(outer, NSCompositingOperation::Copy);
            NSColor::clearColor().set();
            NSRectFillUsingOperation(rect, NSCompositingOperation::Copy);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.ivars().start.set(Some(self.location(event)));
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.update(event);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.update(event);
            let ivars = self.ivars();
            let local = ivars.rect.get();
            ivars.start.set(None);
            if local.size.width < 4.0 || local.size.height < 4.0 {
                // A click, not a drag: let the user try again.
                ivars.rect.set(CGRect::ZERO);
                self.setNeedsDisplay(true);
                return;
            }
            let origin = CGPoint::new(
                ivars.origin.x + local.origin.x,
                ivars.origin.y + local.origin.y,
            );
            let selection = Selection {
                display: ivars.display,
                local,
                global: CGRect::new(origin, local.size),
            };
            self.finish(Some(selection));
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if event.keyCode() as u32 == ESCAPE.key_code {
                self.finish(None);
            }
        }
    }
);

impl OverlayView {
    /// Pointer position, limited to this screen.
    fn location(&self, event: &NSEvent) -> CGPoint {
        let p = self.convertPoint_fromView(event.locationInWindow(), None);
        let size = self.bounds().size;
        CGPoint::new(p.x.clamp(0.0, size.width), p.y.clamp(0.0, size.height))
    }

    /// Reports after the current event, because the callback removes this view.
    fn finish(&self, selection: Option<Selection>) {
        let finish = self.ivars().finish;
        on_main(move |mtm| finish(mtm, selection));
    }

    fn update(&self, event: &NSEvent) {
        let Some(start) = self.ivars().start.get() else {
            return;
        };
        let end = self.location(event);
        let origin = CGPoint::new(start.x.min(end.x), start.y.min(end.y));
        let size = CGSize::new((start.x - end.x).abs(), (start.y - end.y).abs());
        self.ivars().rect.set(CGRect::new(origin, size));
        self.setNeedsDisplay(true);
    }
}

/// AppKit measures from the bottom left of the first screen, everything else from its top left.
/// The conversion is the same in both directions.
fn flip(mtm: MainThreadMarker, rect: CGRect) -> CGRect {
    let height = NSScreen::screens(mtm)
        .firstObject()
        .map_or(0.0, |s| s.frame().size.height);
    let y = height - rect.origin.y - rect.size.height;
    CGRect::new(CGPoint::new(rect.origin.x, y), rect.size)
}

const EVERY_SPACE: NSWindowCollectionBehavior = NSWindowCollectionBehavior::CanJoinAllSpaces
    .union(NSWindowCollectionBehavior::FullScreenAuxiliary)
    .union(NSWindowCollectionBehavior::Stationary);

/// One dimmed window per screen. Dropping it removes them.
pub struct Overlay(Vec<Retained<OverlayWindow>>);

impl Overlay {
    pub fn show(mtm: MainThreadMarker, hint: &str, finish: Finish) -> Self {
        let windows: Vec<_> = NSScreen::screens(mtm)
            .iter()
            .filter_map(|screen| overlay_window(mtm, &screen, hint, finish))
            .collect();
        for window in &windows {
            window.orderFrontRegardless();
        }
        if let Some(first) = windows.first() {
            first.makeKeyAndOrderFront(None);
        }
        Self(windows)
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        for window in &self.0 {
            window.orderOut(None);
        }
    }
}

fn overlay_window(
    mtm: MainThreadMarker,
    screen: &NSScreen,
    hint: &str,
    finish: Finish,
) -> Option<Retained<OverlayWindow>> {
    let display = screen
        .deviceDescription()
        .objectForKey(ns_string!("NSScreenNumber"))?
        .downcast::<NSNumber>()
        .ok()?
        .as_u32();
    let frame = screen.frame();
    let window: Retained<OverlayWindow> = {
        let this = OverlayWindow::alloc(mtm).set_ivars(());
        // SAFETY: the designated initializer of NSPanel, with matching argument types.
        unsafe {
            msg_send![
                super(this),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        }
    };
    // SAFETY: we own the window through `Retained`, so AppKit must not release it as well.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setLevel(NSScreenSaverWindowLevel);
    window.setCollectionBehavior(EVERY_SPACE);
    window.setSharingType(NSWindowSharingType::None);
    window.setHidesOnDeactivate(false);
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    window.setHasShadow(false);
    // Without this, clicks would fall through the clear part.
    window.setIgnoresMouseEvents(false);

    let bounds = CGRect::new(CGPoint::ZERO, frame.size);
    let view = OverlayView::alloc(mtm).set_ivars(OverlayIvars {
        display,
        origin: flip(mtm, frame).origin,
        start: Cell::new(None),
        rect: Cell::new(CGRect::ZERO),
        finish,
    });
    // SAFETY: the designated initializer of NSView.
    let view: Retained<OverlayView> = unsafe { msg_send![super(view), initWithFrame: bounds] };

    let label = NSTextField::labelWithString(&NSString::from_str(hint), mtm);
    label.setTextColor(Some(&NSColor::whiteColor()));
    label.setFont(Some(&NSFont::boldSystemFontOfSize(16.0)));
    label.sizeToFit();
    let size = label.frame().size;
    label.setFrame(CGRect::new(
        CGPoint::new((frame.size.width - size.width) / 2.0, 60.0),
        size,
    ));
    view.addSubview(&label);
    window.setContentView(Some(&view));
    window.makeFirstResponder(Some(&view));
    Some(window)
}

/// Floating panel with a status line and a Stop button. Dropping it removes it.
pub struct ProgressPanel {
    window: Retained<NSPanel>,
    label: Retained<NSTextField>,
}

const PANEL: CGSize = CGSize::new(300.0, 52.0);

impl ProgressPanel {
    /// `area` is the page being captured, in global top-left coordinates. The panel goes to a
    /// corner of that screen where it is not in the way of the scroll events. Clicking Stop sends
    /// `stopCapture:` to `target`.
    pub fn show(mtm: MainThreadMarker, area: CGRect, target: &AnyObject) -> Self {
        let screen = NSScreen::screens(mtm)
            .iter()
            .find(|s| contains(flip(mtm, s.frame()), area.mid()))
            .or(NSScreen::mainScreen(mtm))
            .map_or(CGRect::ZERO, |s| s.visibleFrame());
        let (min, max) = (screen.min(), screen.max());
        let (left, right) = (min.x + 16.0, max.x - PANEL.width - 16.0);
        let (bottom, top) = (min.y + 16.0, max.y - PANEL.height - 48.0);
        let page = flip(mtm, area);
        // Scroll events are sent along the middle of the page.
        let blocks = |p: &CGPoint| {
            let y = page.mid().y;
            y > p.y - 40.0 && y < p.y + PANEL.height + 40.0
        };
        let corners = [(right, top), (left, top), (right, bottom), (left, bottom)]
            .map(|(x, y)| CGPoint::new(x, y));
        let origin = corners
            .into_iter()
            .find(|p| !blocks(p))
            .unwrap_or(corners[0]);

        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::UtilityWindow
            | NSWindowStyleMask::NonactivatingPanel;
        // SAFETY: the designated initializer, called once on a new object.
        let window: Retained<NSPanel> = unsafe {
            msg_send![
                NSPanel::alloc(mtm),
                initWithContentRect: CGRect::new(origin, PANEL),
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        // SAFETY: we own the window through `Retained`, so AppKit must not release it as well.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("Jhotpot"));
        window.setLevel(NSStatusWindowLevel);
        window.setCollectionBehavior(EVERY_SPACE);
        window.setSharingType(NSWindowSharingType::None);
        window.setHidesOnDeactivate(false);
        window.setBecomesKeyOnlyIfNeeded(true);
        window.setMovable(false);

        let label = NSTextField::labelWithString(ns_string!("Starting…"), mtm);
        label.setFrame(CGRect::new(
            CGPoint::new(14.0, 17.0),
            CGSize::new(PANEL.width - 110.0, 18.0),
        ));
        // SAFETY: the target implements `stopCapture:` and lives as long as the app.
        let stop = unsafe {
            NSButton::buttonWithTitle_target_action(
                ns_string!("Stop"),
                Some(target),
                Some(sel!(stopCapture:)),
                mtm,
            )
        };
        stop.setFrame(CGRect::new(
            CGPoint::new(PANEL.width - 88.0, 10.0),
            CGSize::new(76.0, 32.0),
        ));
        if let Some(content) = window.contentView() {
            content.addSubview(&label);
            content.addSubview(&stop);
        }
        window.orderFrontRegardless();
        Self { window, label }
    }

    pub fn set_status(&self, text: &str) {
        self.label.setStringValue(&NSString::from_str(text));
    }

    /// Position in global top-left coordinates.
    pub fn frame(&self, mtm: MainThreadMarker) -> CGRect {
        flip(mtm, self.window.frame())
    }
}

impl Drop for ProgressPanel {
    fn drop(&mut self) {
        self.window.orderOut(None);
    }
}

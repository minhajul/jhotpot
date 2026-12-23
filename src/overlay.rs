//! The dimmed selection overlay and the small progress panel.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAppearanceCustomization, NSBackingStoreType, NSButton, NSColor, NSCompositingOperation,
    NSCursor, NSEvent, NSPanel, NSRectFillUsingOperation, NSScreen, NSScreenSaverWindowLevel,
    NSStatusWindowLevel, NSTextField, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowSharingType, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGRectContainsPoint, CGRectInset, CGRectIntersection, CGRectOffset, CGRectStandardize,
    CGRectUnion,
};
use objc2_foundation::{NSNumber, NSString, ns_string};

use crate::drawing::draw_frame;
use crate::hotkeys::ESCAPE;
use crate::look::{self, Card, paint_sheet};
use crate::page::{Joined, Progress};
use crate::threads::on_main;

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
pub type Finish = Arc<dyn Fn(MainThreadMarker, Option<Selection>) + Send + Sync>;

struct OverlayIvars {
    display: u32,
    /// Pixels per point.
    scale: f64,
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
        fn draw(&self, dirty: CGRect) {
            NSColor::colorWithWhite_alpha(0.0, 0.4).set();
            NSRectFillUsingOperation(dirty, NSCompositingOperation::Copy);
            let rect = self.ivars().rect.get();
            if rect.is_empty() {
                return;
            }
            // A yellow frame around a clear hole.
            look::color(look::YELLOW, 1.0).set();
            let outer = CGRectInset(rect, -2.0, -2.0);
            NSRectFillUsingOperation(outer, NSCompositingOperation::Copy);
            NSColor::clearColor().set();
            NSRectFillUsingOperation(rect, NSCompositingOperation::Copy);

            // The size in pixels, below the frame or inside it at the bottom of the screen.
            let pixels = |points: f64| look::thousands((points * self.ivars().scale) as usize);
            let size = format!("{} × {}", pixels(rect.size.width), pixels(rect.size.height));
            let below = rect.max().y + 20.0;
            let y = if below + 14.0 < self.bounds().size.height {
                below
            } else {
                rect.max().y - 20.0
            };
            let x = rect.mid().x.clamp(60.0, self.bounds().size.width - 60.0);
            look::draw_pill(&size, CGPoint::new(x, y));
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.ivars().start.set(Some(self.location(event)));
            // The hint has done its job and could be in the way.
            self.subviews().iter().for_each(|hint| hint.setHidden(true));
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
                self.subviews().iter().for_each(|hint| hint.setHidden(false));
                self.setNeedsDisplay(true);
                return;
            }
            let selection = Selection {
                display: ivars.display,
                local,
                global: CGRectOffset(local, ivars.origin.x, ivars.origin.y),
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
        let finish = self.ivars().finish.clone();
        on_main(move |mtm| finish(mtm, selection));
    }

    fn update(&self, event: &NSEvent) {
        let Some(start) = self.ivars().start.get() else {
            return;
        };
        let end = self.location(event);
        let size = CGSize::new(end.x - start.x, end.y - start.y);
        let rect = CGRectStandardize(CGRect::new(start, size));
        let old = self.ivars().rect.replace(rect);
        // Only what changed, with the frame and the size: a full screen is a lot of pixels.
        self.setNeedsDisplayInRect(CGRectInset(CGRectUnion(old, rect), -130.0, -40.0));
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
            .filter_map(|screen| overlay_window(mtm, &screen, hint, finish.clone()))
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
        scale: screen.backingScaleFactor(),
        origin: flip(mtm, frame).origin,
        start: Cell::new(None),
        rect: Cell::new(CGRect::ZERO),
        finish,
    });
    // SAFETY: the designated initializer of NSView.
    let view: Retained<OverlayView> = unsafe { msg_send![super(view), initWithFrame: bounds] };

    let label = look::label(mtm, hint, 15.0, look::semibold(), &NSColor::whiteColor());
    let size = label.frame().size;
    let pill = CGSize::new(size.width + 36.0, size.height + 20.0);
    let card = Card::new(mtm, pill, &look::color(look::INK, 0.92), pill.height / 2.0);
    card.add(&label, 18.0, 10.0);
    card.setFrameOrigin(CGPoint::new((frame.size.width - pill.width) / 2.0, 72.0));
    view.addSubview(&card);
    window.setContentView(Some(&view));
    window.makeFirstResponder(Some(&view));
    Some(window)
}

struct JoiningIvars {
    joined: RefCell<Option<Joined>>,
}

define_class!(
    // SAFETY: NSView allows subclassing, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = JoiningIvars]
    #[name = "JhotpotJoiningView"]
    /// Shows the page growing: everything so far, with the last two views on it, yellow and blue,
    /// and green where they were joined.
    struct JoiningView;

    // The signatures match those of NSView.
    impl JoiningView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _: CGRect) {
            let joined = self.ivars().joined.borrow();
            let Some(joined) = &*joined else { return };
            let picture = &joined.picture;
            let space = self.bounds().size;
            let (width, height) = (picture.width as f64, picture.height as f64);
            let scale = (space.width / width).min(space.height / height);
            let size = CGSize::new(width * scale, height * scale);
            let left = (space.width - size.width) / 2.0;
            draw_frame(picture, CGRect::new(CGPoint::new(left, 0.0), size));

            // From rows of the real picture to this view.
            let rows = size.height / joined.height.max(1) as f64;
            let sheet = |top: usize| {
                let origin = CGPoint::new(left, top as f64 * rows);
                CGRect::new(origin, CGSize::new(size.width, joined.view as f64 * rows))
            };
            let [last, now] = joined.tops.map(sheet);
            if last == now {
                return paint_sheet(now, look::BLUE);
            }
            paint_sheet(last, look::YELLOW);
            paint_sheet(now, look::BLUE);
            look::color(look::GREEN, 0.75).set();
            let overlap = CGRectIntersection(last, now);
            NSRectFillUsingOperation(overlap, NSCompositingOperation::SourceOver);
        }
    }
);

/// Floating panel that shows a capture in progress, with a Stop button. Dropping it removes it.
pub struct ProgressPanel {
    window: Retained<NSPanel>,
    view: Retained<JoiningView>,
    label: Retained<NSTextField>,
}

const PANEL_WIDTH: f64 = 204.0;

impl ProgressPanel {
    /// `area` is the page being captured, in global top-left coordinates. The panel goes to a
    /// corner of that screen where it is not in the way of the scroll events. Clicking Stop sends
    /// `stopCapture:` to `target`.
    pub fn show(mtm: MainThreadMarker, area: CGRect, target: &AnyObject) -> Self {
        let screen = NSScreen::screens(mtm)
            .iter()
            .find(|s| CGRectContainsPoint(flip(mtm, s.frame()), area.mid()))
            .or(NSScreen::mainScreen(mtm))
            .map_or(CGRect::ZERO, |s| s.visibleFrame());
        let (min, max) = (screen.min(), screen.max());
        // Low enough to stay clear of the middle, where the scroll events go.
        let height = (screen.size.height / 2.0 - 90.0).clamp(180.0, 340.0);
        let size = CGSize::new(PANEL_WIDTH, height);
        let (left, right) = (min.x + 16.0, max.x - size.width - 16.0);
        let (bottom, top) = (min.y + 16.0, max.y - size.height - 16.0);
        let middle = flip(mtm, area).mid().y;
        let blocks = |p: &CGPoint| middle > p.y - 20.0 && middle < p.y + size.height + 20.0;
        let corners = [(right, top), (left, top), (right, bottom), (left, bottom)]
            .map(|(x, y)| CGPoint::new(x, y));
        let origin = corners
            .into_iter()
            .find(|p| !blocks(p))
            .unwrap_or(corners[0]);

        let window = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            CGRect::new(origin, size),
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        // SAFETY: we own the window through `Retained`, so AppKit must not release it as well.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("Jhotpot"));
        window.setLevel(NSStatusWindowLevel);
        window.setCollectionBehavior(EVERY_SPACE);
        window.setSharingType(NSWindowSharingType::None);
        window.setHidesOnDeactivate(false);
        window.setBecomesKeyOnlyIfNeeded(true);
        window.setMovable(false);
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(true);
        // The panel is dark in both modes, so its button has to be as well.
        window.setAppearance(look::dark().as_deref());

        let card = Card::new(mtm, size, &look::color(look::INK, 0.96), 14.0);
        let view = JoiningView::alloc(mtm).set_ivars(JoiningIvars {
            joined: RefCell::new(None),
        });
        let space = CGSize::new(size.width - 28.0, size.height - 80.0);
        // SAFETY: the designated initializer of NSView.
        let view: Retained<JoiningView> =
            unsafe { msg_send![super(view), initWithFrame: CGRect::new(CGPoint::ZERO, space)] };
        card.add(&view, 14.0, 14.0);
        let white = NSColor::whiteColor();
        let label = look::label(mtm, "Finding the page…", 12.0, look::semibold(), &white);
        label.setFrameSize(CGSize::new(size.width - 98.0, 32.0));
        card.add(&label, 12.0, size.height - 48.0);
        // SAFETY: the target implements `stopCapture:` and lives as long as the app.
        let stop = unsafe {
            NSButton::buttonWithTitle_target_action(
                ns_string!("Stop"),
                Some(target),
                Some(sel!(stopCapture:)),
                mtm,
            )
        };
        stop.setToolTip(Some(ns_string!("Keep what was captured (Esc)")));
        stop.setFrameSize(CGSize::new(66.0, 32.0));
        card.add(&stop, size.width - 78.0, size.height - 48.0);
        window.setContentView(Some(&card));
        window.orderFrontRegardless();
        Self {
            window,
            view,
            label,
        }
    }

    pub fn update(&self, progress: Progress) {
        let text = match progress {
            Progress::Scrolling => "Going to\nthe top…".to_string(),
            Progress::Paused => "Paused while\nyou are here".to_string(),
            Progress::Captured(joined) => {
                let text = format!("{} px\njoined", look::thousands(joined.height));
                self.view.ivars().joined.replace(Some(joined));
                self.view.setNeedsDisplay(true);
                text
            }
        };
        self.label.setStringValue(&NSString::from_str(&text));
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

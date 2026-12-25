//! The parts around a picture in the preview: centring, the map of a long page, and the warning.

use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSButton, NSClipView, NSColor, NSCompositingOperation, NSEvent,
    NSRectFillUsingOperation, NSScrollView, NSTextField, NSView, NSViewBoundsDidChangeNotification,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGRectIntersection;
use objc2_foundation::{NSNotification, NSNotificationCenter, NSString, ns_string};

use crate::drawing::{PictureView, draw_frame};
use crate::look::{self, Card, paint_sheet};
use crate::stitch::Frame;

define_class!(
    // SAFETY: NSClipView allows subclassing, and there is no Drop.
    #[unsafe(super(NSClipView, NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "JhotpotCenteringClipView"]
    /// Keeps a picture that is smaller than the window in the middle of it.
    struct CenteringClipView;

    impl CenteringClipView {
        // The signature matches that of NSClipView.
        #[unsafe(method(constrainBoundsRect:))]
        fn constrain(&self, proposed: CGRect) -> CGRect {
            // SAFETY: the method of the superclass, with the same argument.
            let mut bounds: CGRect =
                unsafe { msg_send![super(self), constrainBoundsRect: proposed] };
            // Not `documentRect`, which is never smaller than this view.
            let Some(document) = self.documentView() else {
                return bounds;
            };
            let document = document.frame().size;
            if bounds.size.width > document.width {
                bounds.origin.x = (document.width - bounds.size.width) / 2.0;
            }
            if bounds.size.height > document.height {
                bounds.origin.y = (document.height - bounds.size.height) / 2.0;
            }
            bounds
        }
    }
);

/// A view that scrolls and zooms `picture`.
pub fn scroll_view(
    mtm: MainThreadMarker,
    picture: &PictureView,
    area: CGRect,
) -> Retained<NSScrollView> {
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), area);
    let clip = CenteringClipView::alloc(mtm).set_ivars(());
    // SAFETY: the designated initializer of NSView.
    let clip: Retained<CenteringClipView> =
        unsafe { msg_send![super(clip), initWithFrame: CGRect::new(CGPoint::ZERO, area.size)] };
    scroll.setContentView(&clip);
    scroll.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    scroll.setHasVerticalScroller(true);
    scroll.setHasHorizontalScroller(true);
    scroll.setAutohidesScrollers(true);
    scroll.setBackgroundColor(&NSColor::underPageBackgroundColor());
    scroll.setDocumentView(Some(picture));
    scroll.setAllowsMagnification(true);
    scroll.setMinMagnification(0.1);
    scroll.setMaxMagnification(4.0);
    // Show the full width of a picture that is wider than the window.
    let fit = area.size.width / picture.frame().size.width;
    if fit < 1.0 {
        scroll.setMagnification(fit);
    }
    // Start at the top, or in the middle if there is nothing to scroll.
    let start = CGRect::new(CGPoint::ZERO, clip.bounds().size);
    clip.scrollToPoint(clip.constrainBoundsRect(start).origin);
    scroll.reflectScrolledClipView(&clip);
    scroll
}

pub struct MapIvars {
    picture: Arc<Frame>,
    scroll: Retained<NSScrollView>,
}

define_class!(
    // SAFETY: NSView allows subclassing, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MapIvars]
    #[name = "JhotpotMapView"]
    /// The whole page at a glance, with the visible part marked. Click or drag to go somewhere.
    pub struct MapView;

    unsafe impl NSObjectProtocol for MapView {}

    // The signatures match those of NSView, and of a notification handler.
    impl MapView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(scrolled:))]
        fn scrolled(&self, _: &NSNotification) {
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _: CGRect) {
            NSColor::underPageBackgroundColor().set();
            NSRectFillUsingOperation(self.bounds(), NSCompositingOperation::SourceOver);
            let MapIvars { picture, scroll } = self.ivars();
            let map = self.map_rect();
            draw_frame(picture, map);
            let Some(document) = scroll.documentView() else { return };
            let rows = map.size.height / document.frame().size.height;
            let visible = scroll.documentVisibleRect();
            let origin = CGPoint::new(map.origin.x, map.origin.y + visible.origin.y * rows);
            let size = CGSize::new(map.size.width, visible.size.height * rows);
            let marked = CGRectIntersection(CGRect::new(origin, size), map);
            // Quiet what is not visible, instead of covering what is.
            NSColor::underPageBackgroundColor().colorWithAlphaComponent(0.55).set();
            let above = CGSize::new(map.size.width, marked.min().y - map.min().y);
            let below = CGSize::new(map.size.width, map.max().y - marked.max().y);
            for rect in [
                CGRect::new(map.origin, above),
                CGRect::new(CGPoint::new(map.origin.x, marked.max().y), below),
            ] {
                NSRectFillUsingOperation(rect, NSCompositingOperation::SourceOver);
            }
            paint_sheet(marked, look::YELLOW);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.go_to(event);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.go_to(event);
        }
    }
);

pub const MAP_WIDTH: f64 = 92.0;
const MAP_MARGIN: f64 = 12.0;

/// Whether a picture is so much higher than its place that a map is worth the space.
pub fn needs_map(picture: f64, place: f64) -> bool {
    picture > place * 1.8
}

impl MapView {
    /// `frame` is the place for the map in the window.
    pub fn new(
        mtm: MainThreadMarker,
        picture: Arc<Frame>,
        scroll: Retained<NSScrollView>,
        frame: CGRect,
    ) -> Retained<Self> {
        let clip = scroll.contentView();
        clip.setPostsBoundsChangedNotifications(true);
        let this = Self::alloc(mtm).set_ivars(MapIvars { picture, scroll });
        // SAFETY: the designated initializer of NSView.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewMinXMargin
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        // SAFETY: the view implements `scrolled:`. The center does not keep a strong reference
        // and forgets the view when it is gone.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &this,
                sel!(scrolled:),
                Some(NSViewBoundsDidChangeNotification),
                Some(&clip),
            );
        }
        this
    }

    /// Where the page is drawn: as wide as possible, but all of it.
    fn map_rect(&self) -> CGRect {
        let picture = &self.ivars().picture;
        let (width, height) = (picture.width as f64, picture.height as f64);
        let space = self.bounds().size;
        let scale = ((space.width - 2.0 * MAP_MARGIN) / width)
            .min((space.height - 2.0 * MAP_MARGIN) / height);
        let size = CGSize::new(width * scale, height * scale);
        CGRect::new(
            CGPoint::new((space.width - size.width) / 2.0, MAP_MARGIN),
            size,
        )
    }

    /// Brings the place under the pointer to the middle of the window.
    fn go_to(&self, event: &NSEvent) {
        let scroll = &self.ivars().scroll;
        let Some(document) = scroll.documentView() else {
            return;
        };
        let map = self.map_rect();
        let pointer = self.convertPoint_fromView(event.locationInWindow(), None);
        let place = ((pointer.y - map.origin.y) / map.size.height).clamp(0.0, 1.0);
        let (page, visible) = (document.frame().size.height, scroll.documentVisibleRect());
        let last = (page - visible.size.height).max(0.0);
        let y = (place * page - visible.size.height / 2.0).clamp(0.0, last);
        document.scrollPoint(CGPoint::new(visible.origin.x, y));
    }
}

/// A yellow strip with a warning about the picture. Its button sends `closeBanner:` to `target`.
pub fn banner(mtm: MainThreadMarker, note: &str, width: f64, target: &AnyObject) -> Retained<Card> {
    const MARGIN: f64 = 16.0;
    const BUTTON: f64 = 20.0;
    let ink = look::color(look::INK, 1.0);
    let label = NSTextField::wrappingLabelWithString(&NSString::from_str(note), mtm);
    label.setTextColor(Some(&ink));
    label.setSelectable(false);
    let space = CGSize::new(width - 3.0 * MARGIN - BUTTON, 200.0);
    let size = CGSize::new(space.width, label.sizeThatFits(space).height);
    label.setFrameSize(size);
    label.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    let strip = CGSize::new(width, size.height + 16.0);
    let card = Card::new(mtm, strip, &look::color(look::YELLOW, 1.0), 0.0);
    card.add(&label, MARGIN, 8.0);
    // SAFETY: the preview implements the action and outlives its window.
    let close = unsafe {
        NSButton::buttonWithImage_target_action(
            &look::symbol("xmark", "Dismiss"),
            Some(target),
            Some(sel!(closeBanner:)),
            mtm,
        )
    };
    close.setBordered(false);
    close.setContentTintColor(Some(&ink));
    close.setToolTip(Some(ns_string!("Dismiss")));
    close.setFrameSize(CGSize::new(BUTTON, BUTTON));
    close.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
    card.add(
        &close,
        width - MARGIN - BUTTON,
        (strip.height - BUTTON) / 2.0,
    );
    card.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin,
    );
    card
}

//! A window in the style of Jhotpot: the symbol, a title, and cards below it. Used for the welcome
//! window and the settings, so that they stay alike.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSButton, NSColor, NSImageView, NSTextField, NSView, NSWindow,
    NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSString, ns_string};

use crate::look::{self, Card};

const WIDTH: f64 = 520.0;
const MARGIN: f64 = 28.0;
/// Between the edge of a card and what is on it.
const PADDING: f64 = 16.0;
/// Width of everything on the sheet.
pub const INNER: f64 = WIDTH - 2.0 * MARGIN;

/// Is filled from the top down, then turned into a window.
pub struct Sheet {
    mtm: MainThreadMarker,
    page: Retained<Card>,
    y: f64,
}

impl Sheet {
    /// Every sheet has the same heading: the symbol, a short title, and about two lines of `intro`.
    pub fn new(mtm: MainThreadMarker, title: &str, intro: &str) -> Self {
        let size = CGSize::new(WIDTH, 0.0);
        let page = Card::new(mtm, size, &NSColor::windowBackgroundColor(), 0.0);
        let mut sheet = Self { mtm, page, y: 44.0 };
        let logo = NSImageView::imageViewWithImage(&look::logo(), mtm);
        logo.setFrameSize(CGSize::new(56.0, 56.0));
        sheet.add(&logo, 0.0);
        sheet.space(70.0);
        let text = NSColor::labelColor();
        sheet.add(&look::label(mtm, title, 22.0, look::bold(), &text), 0.0);
        sheet.space(34.0);
        let intro = sheet.paragraph(intro, 13.0, INNER);
        sheet.add(&intro, 0.0);
        sheet.space(intro.frame().size.height + 12.0);
        sheet.space(8.0);
        sheet
    }

    /// Adds a view at the current height, `x` from the left.
    pub fn add(&self, view: &NSView, x: f64) {
        self.page.add(view, MARGIN + x, self.y);
    }

    /// Moves on down.
    pub fn space(&mut self, height: f64) {
        self.y += height;
    }

    /// Adds a card and moves on below it.
    pub fn card(&mut self, height: f64) -> Retained<Card> {
        let surface = NSColor::labelColor().colorWithAlphaComponent(0.06);
        let card = Card::new(self.mtm, CGSize::new(INNER, height), &surface, 12.0);
        self.add(&card, 0.0);
        self.space(height + 10.0);
        card
    }

    /// Secondary text over several lines.
    pub fn paragraph(&self, text: &str, size: f64, width: f64) -> Retained<NSTextField> {
        let label = NSTextField::wrappingLabelWithString(&NSString::from_str(text), self.mtm);
        label.setFont(Some(&look::font(size, look::regular())));
        label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        label.setSelectable(false);
        let height = label.sizeThatFits(CGSize::new(width, 400.0)).height;
        label.setFrameSize(CGSize::new(width, height));
        label
    }

    /// Puts a name on a card with an explanation below it, `top` from its upper edge.
    pub fn name(&self, card: &Card, top: f64, name: &str, about: &str) -> Retained<NSTextField> {
        let text = NSColor::labelColor();
        let name = look::label(self.mtm, name, 14.0, look::semibold(), &text);
        card.add(&name, PADDING, top + 14.0);
        let about = self.paragraph(about, 12.0, INNER - 150.0);
        card.add(&about, PADDING, top + 36.0);
        about
    }

    /// Ends the sheet with a Done button and turns it into a window. Done closes it.
    pub fn into_window(self, title: &str) -> Retained<NSWindow> {
        let mtm = self.mtm;
        let size = CGSize::new(WIDTH, self.y + 20.0);
        self.page.setFrameSize(size);
        // SAFETY: the designated initializer, called once on a new object. The caller owns the
        // window through `Retained`, so AppKit must not release it as well.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                CGRect::new(CGPoint::ZERO, size),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::FullSizeContentView,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        let done = button(mtm, "Done", &window, objc2::sel!(performClose:));
        done.setKeyEquivalent(ns_string!("\r"));
        done.setFrameSize(CGSize::new(92.0, 32.0));
        self.page.add(&done, WIDTH - MARGIN - 92.0, self.y - 32.0);
        window.setTitle(&NSString::from_str(title));
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setTitlebarAppearsTransparent(true);
        window.setContentView(Some(&self.page));
        window.center();
        window
    }
}

/// Puts a view at the right edge of a card, with its middle `middle` from the upper edge.
pub fn add_right(card: &Card, view: &NSView, middle: f64) {
    let (space, size) = (card.bounds().size, view.frame().size);
    card.add(
        view,
        space.width - PADDING - size.width,
        middle - size.height / 2.0,
    );
}

/// A push button. `target` has to implement `action` and to outlive the button.
pub fn button(
    mtm: MainThreadMarker,
    title: &str,
    target: &AnyObject,
    action: Sel,
) -> Retained<NSButton> {
    // SAFETY: the caller promises that the target fits; all of them are controllers that are
    // never released, or the window that the button is in.
    unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(title),
            Some(target),
            Some(action),
            mtm,
        )
    }
}

//! Building blocks for a window in the style of Jhotpot: the symbol, a title, and cards with rows
//! below it.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSButton, NSColor, NSImageView, NSTextField, NSView, NSWindow,
    NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;

use crate::look::{self, Card};

pub const WIDTH: f64 = 520.0;
pub const MARGIN: f64 = 28.0;
/// Between two cards.
pub const GAP: f64 = 10.0;
/// Between the edge of a card and what is on it.
const PADDING: f64 = 16.0;
/// Width of a card.
pub const INNER: f64 = WIDTH - 2.0 * MARGIN;
/// Heights of a row with an explanation and of one without.
pub const TALL: f64 = 62.0;
pub const SHORT: f64 = 46.0;

/// A window without a visible title bar, for a heading and cards. Closing it keeps it.
pub fn window(mtm: MainThreadMarker, title: &NSString, size: CGSize) -> Retained<NSWindow> {
    // SAFETY: the designated initializer, called once on a new object. We own the window through
    // `Retained`, so AppKit must not release it as well.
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
    window.setTitle(title);
    window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    window.setTitlebarAppearsTransparent(true);
    window
}

/// The symbol with a title beside it, and an introduction below. Its height is where the first card goes.
pub fn heading(mtm: MainThreadMarker, title: &str, intro: &str) -> Retained<Card> {
    let logo = NSImageView::imageViewWithImage(&look::logo(), mtm);
    logo.setFrameSize(CGSize::new(56.0, 56.0));
    let title = look::label(mtm, title, 22.0, look::bold(), &NSColor::labelColor());
    let intro = paragraph(mtm, intro, 13.0, INNER);
    let height = 112.0 + intro.frame().size.height + 20.0;
    let heading = Card::new(mtm, CGSize::new(INNER, height), &NSColor::clearColor(), 0.0);
    heading.add(&logo, 0.0, 44.0);
    // In the middle of the symbol.
    let middle = 44.0 + logo.frame().size.height / 2.0;
    heading.add(&title, 66.0, middle - title.frame().size.height / 2.0);
    heading.add(&intro, 0.0, 112.0);
    heading
}

/// Colour of a card.
pub fn surface() -> Retained<NSColor> {
    NSColor::labelColor().colorWithAlphaComponent(0.06)
}

/// A card with room for `tall` rows with an explanation and `short` ones without.
pub fn card(mtm: MainThreadMarker, tall: usize, short: usize) -> Retained<Card> {
    let height = tall as f64 * TALL + short as f64 * SHORT;
    Card::new(mtm, CGSize::new(INNER, height), &surface(), 12.0)
}

/// Secondary text over several lines.
fn paragraph(mtm: MainThreadMarker, text: &str, size: f64, width: f64) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    label.setFont(Some(&look::font(size, look::regular())));
    label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    label.setSelectable(false);
    let height = label.sizeThatFits(CGSize::new(width, 400.0)).height;
    label.setFrameSize(CGSize::new(width, height));
    label
}

/// The line between two rows, `y` from the upper edge of the card.
fn line(mtm: MainThreadMarker, y: f64) -> Retained<Card> {
    let size = CGSize::new(INNER - 2.0 * PADDING, 1.0);
    let line = Card::new(mtm, size, &NSColor::separatorColor(), 0.0);
    line.setFrameOrigin(CGPoint::new(PADDING, y));
    line
}

/// Fills a card with rows from the top down, with a line between them.
pub struct Rows {
    card: Retained<Card>,
    y: f64,
}

impl Rows {
    pub fn new(card: Retained<Card>) -> Self {
        Self { card, y: 0.0 }
    }

    /// Height of the rows so far.
    pub fn height(&self) -> f64 {
        self.y
    }

    /// Adds a row and returns its explanation.
    pub fn add(&mut self, name: &str, about: &str, control: &NSView) -> Retained<NSTextField> {
        let mtm = control.mtm();
        let height = if about.is_empty() { SHORT } else { TALL };
        if self.y > 0.0 {
            self.card.addSubview(&line(mtm, self.y));
        }
        let text = NSColor::labelColor();
        let name = look::label(mtm, name, 14.0, look::semibold(), &text);
        self.card.add(&name, PADDING, self.y + 14.0);
        let about = paragraph(mtm, about, 12.0, INNER - 150.0);
        self.card.add(&about, PADDING, self.y + 36.0);
        add_right(&self.card, control, self.y + height / 2.0);
        self.y += height;
        about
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
    // never released.
    unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(title),
            Some(target),
            Some(action),
            mtm,
        )
    }
}

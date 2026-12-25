//! The look of Jhotpot: its colours, its symbol, and a few small building blocks.
//!
//! The idea behind all of it is what the app does. Two pictures of a page, yellow and blue, are
//! joined where they overlap, green.

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameDarkAqua, NSBezierPath, NSColor, NSCompositingOperation, NSFont,
    NSFontAttributeName, NSFontWeight, NSFontWeightBold, NSFontWeightRegular, NSFontWeightSemibold,
    NSForegroundColorAttributeName, NSGraphicsContext, NSImage, NSRectFillUsingOperation,
    NSStringDrawing, NSTextField, NSView,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGContext, CGRectInset, CGRectIntersection};
use objc2_foundation::{NSDictionary, NSString};

/// Red, green and blue, 0 to 1.
pub type Color = (f64, f64, f64);

pub const YELLOW: Color = (1.0, 0.871, 0.231);
pub const BLUE: Color = (0.549, 0.812, 1.0);
pub const GREEN: Color = (0.549, 0.706, 0.231);
pub const INK: Color = (0.082, 0.094, 0.102);

pub fn color((r, g, b): Color, alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, alpha)
}

pub fn rounded(rect: CGRect, radius: f64) -> Retained<NSBezierPath> {
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, radius, radius)
}

pub fn regular() -> NSFontWeight {
    // SAFETY: a constant.
    unsafe { NSFontWeightRegular }
}

pub fn semibold() -> NSFontWeight {
    // SAFETY: a constant.
    unsafe { NSFontWeightSemibold }
}

pub fn bold() -> NSFontWeight {
    // SAFETY: a constant.
    unsafe { NSFontWeightBold }
}

/// Digits all have the same width, so counters do not jump.
pub fn font(size: f64, weight: NSFontWeight) -> Retained<NSFont> {
    NSFont::monospacedDigitSystemFontOfSize_weight(size, weight)
}

/// The two pictures in the symbol, in a square with sides of 18.
const SHEETS: [CGRect; 2] = [
    CGRect::new(CGPoint::new(2.0, 1.5), CGSize::new(10.0, 9.5)),
    CGRect::new(CGPoint::new(6.0, 7.0), CGSize::new(10.0, 9.5)),
];

/// In the menu bar only the shape counts; macOS picks the colour.
pub fn menu_bar_icon() -> Retained<NSImage> {
    let image = drawing(18.0, || {
        NSColor::blackColor().set();
        for sheet in SHEETS {
            let path = rounded(CGRectInset(sheet, 0.7, 0.7), 1.8);
            path.setLineWidth(1.4);
            path.stroke();
        }
        NSBezierPath::bezierPathWithRect(CGRectIntersection(SHEETS[0], SHEETS[1])).fill();
    });
    image.setTemplate(true);
    image
}

/// The symbol in colour.
pub fn logo() -> Retained<NSImage> {
    drawing(56.0, || {
        for (rect, sheet) in SHEETS.into_iter().zip([YELLOW, BLUE]) {
            color(sheet, 1.0).set();
            NSBezierPath::bezierPathWithRect(rect).fill();
        }
        color(GREEN, 1.0).set();
        NSBezierPath::bezierPathWithRect(CGRectIntersection(SHEETS[0], SHEETS[1])).fill();
    })
}

/// A square image that `draw` paints in a square with sides of 18.
fn drawing(side: f64, draw: fn()) -> Retained<NSImage> {
    let handler = RcBlock::new(move |rect: CGRect| {
        if let Some(context) = NSGraphicsContext::currentContext() {
            let scale = rect.size.width / 18.0;
            CGContext::scale_ctm(Some(&context.CGContext()), scale, scale);
        }
        draw();
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(CGSize::new(side, side), true, &handler)
}

/// One picture of the page, marked in a smaller view of it.
pub fn paint_sheet(rect: CGRect, sheet: Color) {
    color(sheet, 0.22).set();
    NSRectFillUsingOperation(rect, NSCompositingOperation::SourceOver);
    color(sheet, 1.0).set();
    let edge = NSBezierPath::bezierPathWithRect(CGRectInset(rect, 1.0, 1.0));
    edge.setLineWidth(2.0);
    edge.stroke();
}

/// For controls on a dark card, whatever mode the Mac is in.
pub fn dark() -> Option<Retained<NSAppearance>> {
    // SAFETY: the name is a constant string.
    NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua })
}

pub fn symbol(name: &str, description: &str) -> Retained<NSImage> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        Some(&NSString::from_str(description)),
    )
    .unwrap_or_default()
}

/// A line of text, sized to fit.
pub fn label(
    mtm: MainThreadMarker,
    text: &str,
    size: f64,
    weight: NSFontWeight,
    color: &NSColor,
) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    label.setFont(Some(&font(size, weight)));
    label.setTextColor(Some(color));
    label.sizeToFit();
    label
}

/// A short text on a dark pill, as a view.
pub fn pill(mtm: MainThreadMarker, text: &str, size: f64) -> Retained<Card> {
    let label = label(mtm, text, size, semibold(), &NSColor::whiteColor());
    let inside = label.frame().size;
    let size = CGSize::new(inside.width + 36.0, inside.height + 20.0);
    let card = Card::new(mtm, size, &color(INK, 0.94), size.height / 2.0);
    card.add(&label, 18.0, 10.0);
    card
}

/// Draws a short text in a dark pill, centred at `center`.
pub fn draw_pill(text: &str, center: CGPoint) {
    let text = NSString::from_str(text);
    let font = font(12.0, semibold());
    let white = NSColor::whiteColor();
    // SAFETY: the keys are constant strings, with the documented types as values.
    unsafe {
        let keys = [NSFontAttributeName, NSForegroundColorAttributeName];
        let values: [&AnyObject; 2] = [&font, &white];
        let attributes = NSDictionary::from_slices(&keys, &values);
        let size = text.sizeWithAttributes(Some(&attributes));
        let origin = CGPoint::new(center.x - size.width / 2.0, center.y - size.height / 2.0);
        let pill = CGRectInset(CGRect::new(origin, size), -9.0, -4.0);
        color(INK, 0.92).set();
        rounded(pill, pill.size.height / 2.0).fill();
        text.drawAtPoint_withAttributes(origin, Some(&attributes));
    }
}

pub struct CardIvars {
    fill: Retained<NSColor>,
    radius: f64,
}

define_class!(
    // SAFETY: NSView allows subclassing, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CardIvars]
    #[name = "JhotpotCard"]
    /// A rounded surface to put other views on, with its origin at the top left.
    pub struct Card;

    // The signatures match those of NSView.
    impl Card {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _: CGRect) {
            self.ivars().fill.set();
            rounded(self.bounds(), self.ivars().radius).fill();
        }
    }
);

impl Card {
    pub fn new(mtm: MainThreadMarker, size: CGSize, fill: &NSColor, radius: f64) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CardIvars {
            fill: fill.into(),
            radius,
        });
        // SAFETY: the designated initializer of NSView.
        unsafe { msg_send![super(this), initWithFrame: CGRect::new(CGPoint::ZERO, size)] }
    }

    /// Adds a view with its top left corner at `x`, `y`.
    pub fn add(&self, view: &NSView, x: f64, y: f64) {
        view.setFrameOrigin(CGPoint::new(x, y));
        self.addSubview(view);
    }
}

/// `12345` as `12,345`.
pub fn thousands(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn thousands_are_separated() {
        let cases = [
            (0, "0"),
            (999, "999"),
            (1000, "1,000"),
            (1234567, "1,234,567"),
        ];
        for (number, text) in cases {
            assert_eq!(super::thousands(number), text);
        }
    }
}

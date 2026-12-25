//! The stack of captures at the side of the window: cards that lie on each other, newest on top.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::SystemTime;

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSColor, NSCompositingOperation, NSEvent,
    NSGraphicsContext, NSMenu, NSRectFillUsingOperation, NSScrollView, NSView,
    NSViewBoundsDidChangeNotification, NSViewFrameDidChangeNotification,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGRectContainsPoint, CGRectInset, CGRectIntersectsRect};
use objc2_foundation::{
    NSDate, NSDateFormatter, NSDateFormatterStyle, NSNotification, NSNotificationCenter,
};

use crate::drawing::draw_frame;
use crate::look;
use crate::stitch::Frame;

pub const STACK_WIDTH: f64 = 176.0;
const MARGIN: f64 = 14.0;
const CARD: CGSize = CGSize::new(STACK_WIDTH - 2.0 * MARGIN, 104.0);
/// How far the next card sticks out below. Less than a card, so that they lie on each other.
const STEP: f64 = 90.0;
/// Size of a picture on a card, in pixels.
pub const THUMBNAIL: (usize, usize) = (CARD.width as usize * 2, CARD.height as usize * 2);

/// What a card shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Stays the same while the stack changes around it.
    pub id: usize,
    /// When it was saved. `None` if it is not saved yet.
    pub saved: Option<SystemTime>,
}

pub struct StackIvars {
    entries: RefCell<Vec<Entry>>,
    selected: Cell<Option<usize>>,
    pictures: RefCell<HashMap<usize, Arc<Frame>>>,
    dates: Retained<NSDateFormatter>,
}

define_class!(
    // SAFETY: NSView allows subclassing, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = StackIvars]
    #[name = "JhotpotStackView"]
    /// Tells the delegate of its window with `captureChosen:` when the user chose another card, and
    /// with `stackScrolled:` when other cards came into view.
    pub struct StackView;

    unsafe impl NSObjectProtocol for StackView {}

    // The signatures match those of NSView and NSResponder.
    impl StackView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, dirty: CGRect) {
            NSColor::windowBackgroundColor().set();
            NSRectFillUsingOperation(dirty, NSCompositingOperation::SourceOver);
            let ivars = self.ivars();
            let entries = ivars.entries.borrow();
            let selected = |entry: &Entry| ivars.selected.get() == Some(entry.id);
            let paint = |i: usize, entry: &Entry| {
                if CGRectIntersectsRect(CGRectInset(card(i), -4.0, -4.0), dirty) {
                    let picture = ivars.pictures.borrow().get(&entry.id).cloned();
                    // The top of a page says most about it, so it starts below the card above.
                    let covered = i > 0 && !selected(entry);
                    let covered = if covered { CARD.height - STEP } else { 0.0 };
                    let text = entry.saved.map_or("Not saved".into(), |time| self.when(time));
                    paint_card(card(i), &text, picture.as_ref(), covered, selected(entry));
                }
            };
            // From the bottom of the stack to the top, with the selected card in front.
            let all = entries.iter().enumerate();
            all.clone().rev().for_each(|(i, entry)| paint(i, entry));
            all.filter(|(_, e)| selected(e)).for_each(|(i, entry)| paint(i, entry));
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if let Some(id) = self.entry_at(event) {
                self.choose(id);
            }
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu(&self, event: &NSEvent) -> Option<Retained<NSMenu>> {
            self.context_menu(event)
        }

        #[unsafe(method(scrolled:))]
        fn scrolled(&self, _: &NSNotification) {
            // SAFETY: the action takes an optional object.
            unsafe { self.tryToPerform_with(sel!(stackScrolled:), None) };
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let step = match event.keyCode() {
                125 => 1,
                126 => -1,
                53 => {
                    if let Some(window) = self.window() {
                        window.performClose(None);
                    }
                    return;
                }
                // SAFETY: the method of the superclass, with the same argument.
                _ => return unsafe { msg_send![super(self), keyDown: event] },
            };
            let ivars = self.ivars();
            let next = {
                let entries = ivars.entries.borrow();
                let now = entries.iter().position(|e| Some(e.id) == ivars.selected.get());
                let next = now.map_or(0, |i| i.saturating_add_signed(step));
                entries.get(next).map(|entry| entry.id)
            };
            if let Some(id) = next {
                self.choose(id);
            }
        }
    }
);

/// Place of a card, counted from the top of the stack.
fn card(index: usize) -> CGRect {
    CGRect::new(CGPoint::new(MARGIN, MARGIN + index as f64 * STEP), CARD)
}

fn paint_card(
    rect: CGRect,
    text: &str,
    picture: Option<&Arc<Frame>>,
    covered: f64,
    selected: bool,
) {
    let shape = look::rounded(rect, 9.0);
    // A soft edge, so that the card stands out from the one below it.
    NSColor::blackColor().colorWithAlphaComponent(0.18).set();
    look::rounded(CGRectInset(rect, -1.5, -1.5), 10.5).fill();
    NSColor::controlBackgroundColor().set();
    shape.fill();
    if let (Some(picture), Some(context)) = (picture, NSGraphicsContext::currentContext()) {
        context.saveGraphicsState();
        shape.addClip();
        // The full width, from the top.
        let height = rect.size.width * picture.height as f64 / picture.width as f64;
        let origin = CGPoint::new(rect.origin.x, rect.origin.y + covered);
        draw_frame(
            picture,
            CGRect::new(origin, CGSize::new(rect.size.width, height)),
        );
        context.restoreGraphicsState();
    }
    if selected {
        look::color(look::YELLOW, 1.0).set();
        let edge = look::rounded(CGRectInset(rect, 1.5, 1.5), 8.0);
        edge.setLineWidth(3.0);
        edge.stroke();
    }
    // Low on the card, but where neither the one above nor a selected one below covers it.
    look::draw_pill(text, CGPoint::new(rect.mid().x, rect.max().y - 28.0));
}

impl StackView {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let dates = NSDateFormatter::new();
        dates.setDateStyle(NSDateFormatterStyle::ShortStyle);
        dates.setTimeStyle(NSDateFormatterStyle::ShortStyle);
        dates.setDoesRelativeDateFormatting(true);
        let this = Self::alloc(mtm).set_ivars(StackIvars {
            entries: RefCell::default(),
            selected: Cell::default(),
            pictures: RefCell::default(),
            dates,
        });
        let frame = CGRect::new(CGPoint::ZERO, CGSize::new(STACK_WIDTH, 10.0));
        // SAFETY: the designated initializer of NSView.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// Such as `Today at 11:47`, the way the user's Mac writes it.
    fn when(&self, time: SystemTime) -> String {
        let seconds = time.duration_since(SystemTime::UNIX_EPOCH);
        let seconds = seconds.map_or(0.0, |time| time.as_secs_f64());
        let date = NSDate::dateWithTimeIntervalSince1970(seconds);
        self.ivars().dates.stringFromDate(&date).to_string()
    }

    fn entry_at(&self, event: &NSEvent) -> Option<usize> {
        let p = self.convertPoint_fromView(event.locationInWindow(), None);
        let entries = self.ivars().entries.borrow();
        // Where two lie on each other, the selected card is in front, then the upper one.
        let hit = |(i, _): &(usize, &Entry)| CGRectContainsPoint(card(*i), p);
        let hits: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(hit)
            .map(|h| h.1.id)
            .collect();
        let selected = self.ivars().selected.get();
        let front = hits.iter().find(|&&id| Some(id) == selected);
        front.or(hits.first()).copied()
    }

    fn context_menu(&self, event: &NSEvent) -> Option<Retained<NSMenu>> {
        let id = self.entry_at(event)?;
        self.choose(id);
        let saved = self
            .ivars()
            .entries
            .borrow()
            .iter()
            .any(|e| e.id == id && e.saved.is_some());
        let menu = NSMenu::new(self.mtm());
        let mut items: Vec<(&str, Sel)> =
            vec![("Copy", sel!(copy:)), ("Save as PNG…", sel!(savePng:))];
        if saved {
            items.push(("Show in Finder", sel!(showInFinder:)));
            items.push(("Move to Trash", sel!(removeCapture:)));
        } else {
            items.push(("Discard", sel!(removeCapture:)));
        }
        for (title, action) in items {
            // The delegate of the window gets these along the responder chain.
            menu.addItem(&crate::menu_item(self.mtm(), title, action, ""));
        }
        Some(menu)
    }

    /// The user chose a card.
    fn choose(&self, id: usize) {
        if self.ivars().selected.get() != Some(id) {
            self.select(Some(id));
            // SAFETY: the action takes an optional object.
            unsafe { self.tryToPerform_with(sel!(captureChosen:), None) };
        }
    }

    pub fn selected(&self) -> Option<usize> {
        self.ivars().selected.get()
    }

    /// Selects a card without telling anyone, and scrolls to it.
    pub fn select(&self, id: Option<usize>) {
        let old = self.ivars().selected.replace(id);
        if let Some(index) = id.and_then(|id| self.index(id)) {
            self.glide_to(CGRectInset(card(index), 0.0, -MARGIN));
        }
        old.into_iter().chain(id).for_each(|id| self.redraw(id));
    }

    fn index(&self, id: usize) -> Option<usize> {
        self.ivars()
            .entries
            .borrow()
            .iter()
            .position(|e| e.id == id)
    }

    fn redraw(&self, id: usize) {
        if let Some(index) = self.index(id) {
            self.setNeedsDisplayInRect(CGRectInset(card(index), -4.0, -4.0));
        }
    }

    /// The cards in view, counted from the top, with as many again above and below.
    pub fn near_view(&self) -> Range<usize> {
        let view = self.enclosingScrollView().map(|s| s.documentVisibleRect());
        let view = view.unwrap_or(self.bounds());
        let card = |y: f64| (y / STEP).max(0.0) as usize;
        card(view.min().y - view.size.height)..card(view.max().y + view.size.height) + 1
    }

    /// Scrolls just far enough to show `rect`, without a jump.
    fn glide_to(&self, rect: CGRect) {
        let Some(scroll) = self.enclosingScrollView() else {
            return;
        };
        let (clip, visible) = (scroll.contentView(), scroll.documentVisibleRect());
        let y = if rect.min().y < visible.min().y {
            rect.min().y
        } else if rect.max().y > visible.max().y {
            rect.max().y - visible.size.height
        } else {
            return;
        };
        let last = (self.frame().size.height - visible.size.height).max(0.0);
        NSAnimationContext::beginGrouping();
        NSAnimationContext::currentContext().setDuration(0.16);
        clip.animator()
            .setBoundsOrigin(CGPoint::new(0.0, y.clamp(0.0, last)));
        NSAnimationContext::endGrouping();
        scroll.reflectScrolledClipView(&clip);
    }

    pub fn set_entries(&self, entries: Vec<Entry>) {
        let ivars = self.ivars();
        if *ivars.entries.borrow() == entries {
            return;
        }
        ivars
            .pictures
            .borrow_mut()
            .retain(|id, _| entries.iter().any(|e| e.id == *id));
        let last = card(entries.len().saturating_sub(1)).max().y;
        ivars.entries.replace(entries);
        // At least as high as its place, so that the background covers it.
        let space = self
            .enclosingScrollView()
            .map_or(0.0, |s| s.contentSize().height);
        self.setFrameSize(CGSize::new(STACK_WIDTH, (last + MARGIN).max(space)));
        self.setNeedsDisplay(true);
    }

    pub fn set_picture(&self, id: usize, picture: Arc<Frame>) {
        self.ivars().pictures.borrow_mut().insert(id, picture);
        self.redraw(id);
    }

    /// Its place in the window: at the left, over the full height.
    pub fn in_scroll_view(&self, height: f64) -> Retained<NSScrollView> {
        let frame = CGRect::new(CGPoint::ZERO, CGSize::new(STACK_WIDTH, height));
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(self.mtm()), frame);
        scroll.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setBackgroundColor(&NSColor::windowBackgroundColor());
        scroll.setDocumentView(Some(self));
        let clip = scroll.contentView();
        clip.setPostsBoundsChangedNotifications(true);
        clip.setPostsFrameChangedNotifications(true);
        // SAFETY: the view implements `scrolled:`. The center does not keep a strong reference
        // and forgets the view when it is gone.
        unsafe {
            for name in [
                NSViewBoundsDidChangeNotification,
                NSViewFrameDidChangeNotification,
            ] {
                NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                    self,
                    sel!(scrolled:),
                    Some(name),
                    Some(&clip),
                );
            }
        }
        scroll
    }
}

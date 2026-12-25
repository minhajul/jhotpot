//! The view that shows a picture and lets the user draw on it and change what was drawn.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSControl, NSControlTextEditingDelegate, NSCursor, NSEvent,
    NSEventModifierFlags, NSFont, NSFrameRectWithWidth, NSGraphicsContext, NSRectFill, NSTextField,
    NSTextFieldDelegate, NSTextView, NSView, NSWindingRule,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGContext, CGImage, CGRectContainsPoint, CGRectInset, CGRectIntersection, CGRectIntersectsRect,
    CGRectUnion,
};
use objc2_foundation::{NSNotification, NSUndoManager, ns_string};

use crate::capture::{PixelRect, to_image};
use crate::crop::{self, Grab};
use crate::hotkeys::DELETE_KEYS;
use crate::look::{self, color};
use crate::marks::{Before, Drawing, Mark, Style, Tool, Version, between, constrain};
use crate::stitch::Frame;

/// Draws a whole picture into a view with its origin at the top left.
pub fn draw_frame(frame: &Arc<Frame>, rect: CGRect) {
    if let Some(image) = to_image(frame, 0, frame.height) {
        draw_image(&image, rect);
    }
}

/// CoreGraphics draws images upside down in such a view, so turn them around.
fn draw_image(image: &CGImage, rect: CGRect) {
    let Some(context) = NSGraphicsContext::currentContext() else {
        return;
    };
    let context = context.CGContext();
    let context = Some(&*context);
    CGContext::save_g_state(context);
    CGContext::translate_ctm(context, rect.origin.x, rect.max().y);
    CGContext::scale_ctm(context, 1.0, -1.0);
    CGContext::draw_image(context, CGRect::new(CGPoint::ZERO, rect.size), Some(image));
    CGContext::restore_g_state(context);
}

/// For edges that move sideways, and up and down.
#[expect(deprecated, reason = "what replaces them needs macOS 15")]
fn resize_cursors() -> (Retained<NSCursor>, Retained<NSCursor>) {
    (
        NSCursor::resizeLeftRightCursor(),
        NSCursor::resizeUpDownCursor(),
    )
}

/// What the pointer is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Selecting and moving marks.
    Select,
    Draw(Tool),
    Crop,
    /// Marking an area whose text is copied.
    Read,
}

/// The tools in the order of the toolbar: key, symbol and name. The first one puts the others away.
pub const TOOLS: [(char, &str, &str, Mode); 8] = [
    ('v', "cursorarrow", "Select and move", Mode::Select),
    ('a', "arrow.up.right", "Arrow", Mode::Draw(Tool::Arrow)),
    ('r', "rectangle", "Rectangle", Mode::Draw(Tool::Rectangle)),
    ('p', "scribble", "Pen", Mode::Draw(Tool::Pen)),
    ('t', "textformat", "Text", Mode::Draw(Tool::Text)),
    ('h', "rectangle.fill", "Hide", Mode::Draw(Tool::Hide)),
    ('c', "crop", "Crop", Mode::Crop),
    ('x', "text.viewfinder", "Copy text", Mode::Read),
];

/// How near to an edge of the crop it can be taken, in points on screen.
const EDGE: f64 = 9.0;

/// What the pointer is doing while its button is down.
enum Drag {
    Crop {
        grab: Grab,
        /// The area from before, and the one as it is now.
        before: CGRect,
        now: CGRect,
    },
    New(Mark),
    /// From here to the end of `area`.
    Read(CGPoint),
    /// Moves the selected mark, or one of its handles.
    Change {
        handle: Option<usize>,
        last: CGPoint,
        before: Before,
        moved: bool,
    },
}

struct Typing {
    field: Retained<NSTextField>,
    /// What the text will become. Its text is only filled in at the end.
    mark: Mark,
    /// The mark that is being changed, if it is not a new one.
    index: Option<usize>,
}

pub struct PictureIvars {
    frame: Arc<Frame>,
    scale: f64,
    mode: Cell<Mode>,
    /// For new marks.
    style: Cell<Style>,
    drawing: RefCell<Drawing>,
    drag: RefCell<Option<Drag>>,
    /// Its text is being read, or will be.
    area: Cell<Option<CGRect>>,
    typing: RefCell<Option<Typing>>,
}

/// Handles the keys of the tools, and Esc. The preview does that, as the delegate of the window.
/// Returns whether it was one of them.
pub fn choose_tool(view: &NSView, event: &NSEvent) -> bool {
    let shortcut = NSEventModifierFlags::Command
        | NSEventModifierFlags::Control
        | NSEventModifierFlags::Option;
    // Dead keys have no character yet, which is fine here.
    let key = event.charactersIgnoringModifiers();
    let key = key.filter(|key| {
        let key = key.to_string().to_lowercase();
        key == "\u{1b}" || TOOLS.iter().any(|tool| key.starts_with(tool.0))
    });
    // SAFETY: the action takes an object, and the key is a string.
    !event.modifierFlags().intersects(shortcut)
        && key.is_some_and(|key| unsafe {
            view.tryToPerform_with(sel!(chooseToolWithKey:), Some(&key))
        })
}

define_class!(
    // SAFETY: NSView allows subclassing, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PictureIvars]
    #[name = "JhotpotPictureView"]
    /// Shows a picture and lets the user draw on it. Tells the delegate of its window with
    /// `drawingChanged:` when the marks or the selection changed, and with `readArea:` when the text
    /// of `area` should be copied.
    pub struct PictureView;

    unsafe impl NSObjectProtocol for PictureView {}

    // SAFETY: the signatures match the protocol.
    unsafe impl NSControlTextEditingDelegate for PictureView {
        #[unsafe(method(controlTextDidEndEditing:))]
        fn text_did_end_editing(&self, _: &NSNotification) {
            self.finish_typing(true);
        }

        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn text_command(&self, _: &NSControl, _: &NSTextView, command: Sel) -> bool {
            // Esc drops the text instead of closing the window.
            let cancel = command == sel!(cancelOperation:);
            if cancel {
                self.finish_typing(false);
            }
            cancel
        }
    }

    unsafe impl NSTextFieldDelegate for PictureView {}

    // The signatures match those of NSView and NSResponder.
    impl PictureView {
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
            self.draw_rows(dirty);
            let ivars = self.ivars();
            let drawing = ivars.drawing.borrow();
            let edited = ivars.typing.borrow().as_ref().and_then(|t| t.index);
            for (i, mark) in drawing.marks().iter().enumerate() {
                // The text field shows the one that is being changed.
                if Some(i) != edited && CGRectIntersectsRect(mark.bounds(), dirty) {
                    mark.paint();
                }
            }
            if let Some(Drag::New(mark)) = &*ivars.drag.borrow() {
                mark.paint();
            }
            self.paint_crop();
            if let Some(area) = ivars.area.get() {
                look::paint_sheet(area, look::BLUE);
            }
            if edited.is_none() && let Some(mark) = drawing.selected_mark() {
                self.paint_selection(mark);
            }
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            let visible = self.visibleRect();
            let cursor = match self.ivars().mode.get() {
                Mode::Draw(Tool::Text) => NSCursor::IBeamCursor(),
                Mode::Draw(_) | Mode::Read => NSCursor::crosshairCursor(),
                Mode::Crop => {
                    let (area, reach) = (self.crop_area(), EDGE * self.screen_point());
                    let (min, size) = (area.min(), area.size);
                    let edge = |x: f64, y: f64, width: f64, height: f64, cursor: &NSCursor| {
                        let line = CGRect::new(CGPoint::new(x, y), CGSize::new(width, height));
                        self.addCursorRect_cursor(CGRectInset(line, -reach, -reach), cursor);
                    };
                    let (across, along) = resize_cursors();
                    edge(min.x, min.y, 0.0, size.height, &across);
                    edge(area.max().x, min.y, 0.0, size.height, &across);
                    edge(min.x, min.y, size.width, 0.0, &along);
                    edge(min.x, area.max().y, size.width, 0.0, &along);
                    NSCursor::crosshairCursor()
                }
                Mode::Select => {
                    // Marks can be moved.
                    for mark in self.ivars().drawing.borrow().marks() {
                        if CGRectIntersectsRect(mark.bounds(), visible) {
                            self.addCursorRect_cursor(mark.bounds(), &NSCursor::openHandCursor());
                        }
                    }
                    return;
                }
            };
            self.addCursorRect_cursor(visible, &cursor);
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let shortcut = NSEventModifierFlags::Command
                | NSEventModifierFlags::Control
                | NSEventModifierFlags::Option;
            if event.modifierFlags().intersects(shortcut) {
                // SAFETY: the method of the superclass, with the same argument.
                return unsafe { msg_send![super(self), keyDown: event] };
            }
            if self.key_for_selection(event) || self.key_for_crop(event) {
                return;
            }
            // The rest scrolls.
            if !choose_tool(self, event) {
                // SAFETY: the method of the superclass, with the same argument.
                unsafe { msg_send![super(self), keyDown: event] }
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if self.finish_typing(true) {
                // This click only ended the text.
                return;
            }
            let ivars = self.ivars();
            let (p, slack) = (self.location(event), 6.0 * self.screen_point());
            // Holding Cmd is a short cut to selecting and moving.
            let command = event.modifierFlags().contains(NSEventModifierFlags::Command);
            let mode = if command { Mode::Select } else { ivars.mode.get() };
            let tool = match mode {
                Mode::Select => None,
                Mode::Draw(tool) => Some(tool),
                Mode::Read => {
                    // Not while the last one is still being read.
                    if ivars.area.get().is_none() {
                        ivars.drag.replace(Some(Drag::Read(p)));
                    }
                    return;
                }
                Mode::Crop => {
                    let before = self.crop_area();
                    let reach = EDGE * self.screen_point();
                    let grab = crop::edges_at(before, p, reach).unwrap_or(Grab::New(p));
                    let now = before;
                    ivars.drag.replace(Some(Drag::Crop { grab, before, now }));
                    return;
                }
            };

            // First the handles of what is selected.
            let handle = ivars.drawing.borrow().selected_mark().and_then(|mark| {
                let near = |h: &CGPoint| (h.x - p.x).hypot(h.y - p.y) <= 1.5 * slack;
                mark.handles().iter().position(near)
            });
            let handle = handle.filter(|_| tool.is_none());
            if handle.is_some() {
                return self.start_change(handle, p);
            }
            let hit = ivars.drawing.borrow().mark_at(p, slack, tool.is_none());
            let is_text = |i: usize| ivars.drawing.borrow().marks()[i].tool == Tool::Text;
            let takes = |i: usize| match tool {
                None => true,
                Some(Tool::Text) => is_text(i) && ivars.drawing.borrow().selected() == Some(i),
                // Any other tool always draws. Moving a black box away instead of adding another
                // would uncover what it hides.
                Some(_) => false,
            };
            if let Some(i) = hit.filter(|&i| {
                is_text(i) && (event.clickCount() == 2 || tool == Some(Tool::Text) && !takes(i))
            }) {
                return self.edit_text(i);
            }
            if let Some(i) = hit.filter(|&i| takes(i)) {
                self.select(Some(i));
                return self.start_change(None, p);
            }
            self.select(None);
            let Some(tool) = tool else { return };
            let mark = Mark::new(tool, ivars.style.get(), p);
            if tool == Tool::Text {
                return self.start_typing(mark, None);
            }
            self.setNeedsDisplayInRect(mark.bounds());
            ivars.drag.replace(Some(Drag::New(mark)));
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let ivars = self.ivars();
            let p = self.location(event);
            let shift = event.modifierFlags().contains(NSEventModifierFlags::Shift);
            let changed = match &mut *ivars.drag.borrow_mut() {
                None => return,
                Some(Drag::Crop { grab, before, now }) => {
                    let old = std::mem::replace(now, crop::drag(*before, *grab, p, shift));
                    crop::moved(old, *now, 12.0 * self.screen_point())
                }
                Some(Drag::Read(start)) => {
                    let area = between(*start, p);
                    let old = ivars.area.replace(Some(area));
                    vec![CGRectInset(CGRectUnion(old.unwrap_or(area), area), -2.0, -2.0)]
                }
                Some(Drag::New(mark)) => {
                    let before = mark.bounds();
                    let start = mark.origin();
                    mark.drag_to(if shift { constrain(mark.tool, start, p) } else { p });
                    vec![CGRectUnion(before, mark.bounds())]
                }
                Some(Drag::Change { handle, last, moved, .. }) => {
                    let mut drawing = ivars.drawing.borrow_mut();
                    let Some(index) = drawing.selected() else { return };
                    let mark = drawing.mark_mut(index);
                    let before = self.selection_bounds(mark);
                    match handle {
                        Some(handle) => *handle = mark.move_handle(*handle, p, shift),
                        None => mark.move_by(p.x - last.x, p.y - last.y),
                    }
                    *last = p;
                    *moved = true;
                    vec![CGRectUnion(before, self.selection_bounds(mark))]
                }
            };
            changed.into_iter().for_each(|rect| self.setNeedsDisplayInRect(rect));
            let pointer = self.convertPoint_fromView(event.locationInWindow(), None);
            if !CGRectContainsPoint(self.visibleRect(), pointer) {
                self.autoscroll(event);
            }
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _: &NSEvent) {
            let drag = self.ivars().drag.take();
            match drag {
                Some(Drag::Crop { now, .. }) => {
                    // Too small to have been meant.
                    if now.size.width >= 3.0 && now.size.height >= 3.0 {
                        self.set_crop(now);
                    }
                    self.changed();
                }
                Some(Drag::Read(_)) => {
                    let size = self.ivars().area.get().map_or(CGSize::ZERO, |area| area.size);
                    if size.width < 3.0 || size.height < 3.0 {
                        return self.clear_area();
                    }
                    // SAFETY: the action takes an optional object.
                    unsafe { self.tryToPerform_with(sel!(readArea:), None) };
                }
                Some(Drag::New(mark)) => {
                    self.setNeedsDisplayInRect(self.selection_bounds(&mark));
                    if !mark.is_accidental() {
                        self.ivars().drawing.borrow_mut().add(mark);
                        self.changed();
                    }
                }
                Some(Drag::Change { before, moved: true, .. }) => {
                    self.ivars().drawing.borrow_mut().end_change(before);
                    self.changed();
                }
                _ => {}
            }
        }
    }
);

impl PictureView {
    pub fn new(
        mtm: MainThreadMarker,
        frame: Arc<Frame>,
        scale: f64,
        style: Style,
    ) -> Retained<Self> {
        let size = CGSize::new(frame.width as f64 / scale, frame.height as f64 / scale);
        let this = Self::alloc(mtm).set_ivars(PictureIvars {
            frame,
            scale,
            mode: Cell::new(Mode::Select),
            style: Cell::new(style),
            drawing: RefCell::default(),
            drag: RefCell::default(),
            area: Cell::default(),
            typing: RefCell::default(),
        });
        // SAFETY: the designated initializer of NSView.
        unsafe { msg_send![super(this), initWithFrame: CGRect::new(CGPoint::ZERO, size)] }
    }

    /// Draws only the rows that are needed, so a very tall picture stays cheap.
    fn draw_rows(&self, dirty: CGRect) {
        let PictureIvars { frame, scale, .. } = self.ivars();
        let first = (dirty.min().y * scale).floor().max(0.0) as usize;
        let last = ((dirty.max().y * scale).ceil().max(0.0) as usize).min(frame.height);
        if first >= last {
            return;
        }
        let size = CGSize::new(frame.width as f64 / scale, (last - first) as f64 / scale);
        let origin = CGPoint::new(0.0, first as f64 / scale);
        if let Some(image) = to_image(frame, first, last - first) {
            draw_image(&image, CGRect::new(origin, size));
        }
    }

    /// Size of a point on screen, which depends on the zoom.
    fn screen_point(&self) -> f64 {
        self.enclosingScrollView()
            .map_or(1.0, |scroll| 1.0 / scroll.magnification())
    }

    /// An outline, and handles where the shape can be changed.
    fn paint_selection(&self, mark: &Mark) {
        let point = self.screen_point();
        let accent = NSColor::controlAccentColor();
        accent.set();
        let mut handles = mark.handles();
        if self.has_tool() {
            // They cannot be used now.
            handles.clear();
        }
        if handles.is_empty() {
            let outline = look::rounded(mark.bounds(), 3.0 * point);
            outline.setLineWidth(point);
            outline.stroke();
        }
        for handle in handles {
            let center = CGRect::new(handle, CGSize::ZERO);
            let dot = NSBezierPath::bezierPathWithOvalInRect(CGRectInset(
                center,
                -4.5 * point,
                -4.5 * point,
            ));
            NSColor::whiteColor().set();
            dot.fill();
            accent.set();
            dot.setLineWidth(1.5 * point);
            dot.stroke();
        }
    }

    /// The part of the picture that is kept, in points.
    fn crop_area(&self) -> CGRect {
        let ivars = self.ivars();
        if let Some(Drag::Crop { now, .. }) = &*ivars.drag.borrow() {
            return *now;
        }
        let crop = ivars.drawing.borrow().version().crop;
        crop.map_or(self.bounds(), |crop| crop.to_points(ivars.scale))
    }

    fn set_crop(&self, area: CGRect) {
        let PictureIvars { frame, scale, .. } = self.ivars();
        let crop = PixelRect::nearest(area, *scale, frame.width, frame.height);
        let all = (crop.width, crop.height) == (frame.width, frame.height);
        let mut drawing = self.ivars().drawing.borrow_mut();
        drawing.set_crop((!all).then_some(crop));
    }

    /// The area the user has marked to copy its text.
    pub fn area(&self) -> Option<PixelRect> {
        let PictureIvars { frame, scale, .. } = self.ivars();
        let area = self.ivars().area.get()?;
        Some(PixelRect::nearest(area, *scale, frame.width, frame.height))
    }

    pub fn clear_area(&self) {
        self.ivars().area.set(None);
        self.setNeedsDisplay(true);
    }

    /// Makes everything darker that is not kept, and shows the edges while they can be moved.
    fn paint_crop(&self) {
        let (all, area, point) = (self.bounds(), self.crop_area(), self.screen_point());
        let shade = NSBezierPath::bezierPathWithRect(all);
        shade.appendBezierPathWithRect(CGRectIntersection(area, all));
        shade.setWindingRule(NSWindingRule::EvenOdd);
        look::color(look::INK, 0.62).set();
        shade.fill();
        if !self.is_cropping() {
            return;
        }
        let edge = |color, inset: f64, width: f64| {
            look::color(color, 1.0).set();
            NSFrameRectWithWidth(
                CGRectInset(area, inset * point, inset * point),
                width * point,
            );
        };
        // Yellow on black can be seen on every page.
        edge(look::INK, 0.0, 3.0);
        edge(look::YELLOW, 0.75, 1.5);
        // Inside, so that all of the corners can be seen at the edge of the picture.
        let (min, max, side) = (area.min(), area.max(), 10.0 * point);
        for x in [min.x, max.x - side] {
            for y in [min.y, max.y - side] {
                NSRectFill(CGRect::new(CGPoint::new(x, y), CGSize::new(side, side)));
            }
        }
    }

    /// While cropping, Return is done with it.
    fn key_for_crop(&self, event: &NSEvent) -> bool {
        // SAFETY: the action takes a string.
        matches!(event.keyCode(), 36 | 76)
            && self.is_cropping()
            && unsafe { self.tryToPerform_with(sel!(chooseToolWithKey:), Some(ns_string!("v"))) }
    }

    /// Returns whether there was something to go back from.
    fn remove_crop(&self) -> bool {
        let cropped = self.ivars().drawing.borrow().version().crop.is_some();
        if cropped {
            self.ivars().drawing.borrow_mut().set_crop(None);
            self.changed();
        }
        cropped
    }

    /// Everything that is drawn for a mark when it is selected.
    fn selection_bounds(&self, mark: &Mark) -> CGRect {
        let margin = -8.0 * self.screen_point();
        CGRectInset(mark.bounds(), margin, margin)
    }

    /// Pointer position, limited to the picture.
    fn location(&self, event: &NSEvent) -> CGPoint {
        let p = self.convertPoint_fromView(event.locationInWindow(), None);
        let size = self.bounds().size;
        CGPoint::new(p.x.clamp(0.0, size.width), p.y.clamp(0.0, size.height))
    }

    /// Redraws, and tells the preview that marks or selection are different now.
    fn changed(&self) {
        // All of it, also what is scrolled out of view: AppKit keeps what it has drawn there, and
        // a black box must not seem to be there when it is not. Only visible parts are drawn now.
        self.setNeedsDisplay(true);
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self);
        }
        // SAFETY: the action takes an optional object.
        unsafe { self.tryToPerform_with(sel!(drawingChanged:), None) };
    }

    fn select(&self, index: Option<usize>) {
        let before = self.ivars().drawing.borrow().selected();
        if before != index {
            self.ivars().drawing.borrow_mut().select(index);
            self.changed();
        }
    }

    /// Selects nothing. Returns whether something was selected.
    pub fn deselect(&self) -> bool {
        let selected = self.ivars().drawing.borrow().selected().is_some();
        self.select(None);
        selected
    }

    fn start_change(&self, handle: Option<usize>, p: CGPoint) {
        let before = self.ivars().drawing.borrow().start_change();
        self.ivars().drag.replace(Some(Drag::Change {
            handle,
            last: p,
            before,
            moved: false,
        }));
    }

    /// Delete removes the selected mark or the crop. The arrow keys move the mark, with Shift by more.
    fn key_for_selection(&self, event: &NSEvent) -> bool {
        if DELETE_KEYS.contains(&event.keyCode().into()) {
            return self.remove_selection();
        }
        let ivars = self.ivars();
        let Some(index) = ivars.drawing.borrow().selected() else {
            return false;
        };
        let shift = event.modifierFlags().contains(NSEventModifierFlags::Shift);
        let step = if shift { 10.0 } else { 1.0 };
        let (dx, dy) = match event.keyCode() {
            123 => (-step, 0.0),
            124 => (step, 0.0),
            125 => (0.0, step),
            126 => (0.0, -step),
            _ => return false,
        };
        let mut drawing = ivars.drawing.borrow_mut();
        drawing.change(|marks| marks[index].move_by(dx, dy));
        drop(drawing);
        self.changed();
        true
    }

    /// Removes the selected mark, or the crop while cropping. Returns whether there was one.
    pub fn remove_selection(&self) -> bool {
        let selected = self.ivars().drawing.borrow().selected();
        if let Some(index) = selected {
            self.ivars().drawing.borrow_mut().remove(index);
            self.changed();
        }
        selected.is_some() || self.is_cropping() && self.remove_crop()
    }

    pub fn set_mode(&self, mode: Mode) {
        self.finish_typing(true);
        self.ivars().mode.set(mode);
        // Changing the tool is also how to be done with a mark, except to go and move it.
        if mode != Mode::Select {
            self.deselect();
        }
        self.changed();
    }

    pub fn has_selection(&self) -> bool {
        self.ivars().drawing.borrow().selected().is_some()
    }

    pub fn has_tool(&self) -> bool {
        self.ivars().mode.get() != Mode::Select
    }

    pub fn is_reading(&self) -> bool {
        self.ivars().mode.get() == Mode::Read
    }

    pub fn is_cropping(&self) -> bool {
        self.ivars().mode.get() == Mode::Crop
    }

    /// Width and height in pixels of what is kept.
    pub fn size(&self) -> (usize, usize) {
        let PictureIvars { frame, drawing, .. } = self.ivars();
        let crop = drawing.borrow().version().crop;
        crop.map_or((frame.width, frame.height), |c| (c.width, c.height))
    }

    pub fn can_undo(&self) -> bool {
        self.ivars().typing.borrow().is_some() || self.ivars().drawing.borrow().can_undo()
    }

    pub fn can_redo(&self) -> bool {
        let text = self.text_undo_manager();
        text.is_some_and(|manager| manager.canRedo()) || self.ivars().drawing.borrow().can_redo()
    }

    /// The style of the text being typed or the selected mark, otherwise that of new marks.
    /// `None` if colours make no difference now.
    pub fn style(&self) -> Option<Style> {
        let ivars = self.ivars();
        if let Some(typing) = &*ivars.typing.borrow() {
            return Some(typing.mark.style);
        }
        let selected = ivars.drawing.borrow().selected_mark().cloned();
        match selected {
            Some(mark) => (mark.tool != Tool::Hide).then_some(mark.style),
            None => match ivars.mode.get() {
                Mode::Select | Mode::Crop | Mode::Read | Mode::Draw(Tool::Hide) => None,
                Mode::Draw(_) => Some(ivars.style.get()),
            },
        }
    }

    /// Changes the style of the text being typed or of the selected mark, and of new marks.
    pub fn set_style(&self, style: Style) {
        let ivars = self.ivars();
        ivars.style.set(style);
        if let Some(typing) = &mut *ivars.typing.borrow_mut() {
            typing.mark.style = style;
            self.show_style(typing);
            return;
        }
        let selected = ivars.drawing.borrow().selected();
        if let Some(index) = selected {
            let mut drawing = ivars.drawing.borrow_mut();
            let mark = &drawing.marks()[index];
            if mark.tool != Tool::Hide && mark.style != style {
                drawing.change(|marks| marks[index].style = style);
            }
        }
        self.changed();
    }

    /// Keeps the changes to the text being typed.
    fn text_undo_manager(&self) -> Option<Retained<NSUndoManager>> {
        let field = self.ivars().typing.borrow().as_ref()?.field.clone();
        field.currentEditor()?.undoManager()
    }

    /// Undoes the last change. While typing, that is a change to the text; if there is none left,
    /// the text itself goes, and redo brings it back.
    pub fn undo(&self) {
        if let Some(manager) = self.text_undo_manager()
            && manager.canUndo()
        {
            return manager.undo();
        }
        let before = self.ivars().drawing.borrow().version().id;
        if !self.finish_typing(true) || self.ivars().drawing.borrow().version().id != before {
            self.ivars().drawing.borrow_mut().undo();
            self.changed();
        }
    }

    pub fn redo(&self) {
        if let Some(manager) = self.text_undo_manager()
            && manager.canRedo()
        {
            return manager.redo();
        }
        if !self.finish_typing(true) {
            self.ivars().drawing.borrow_mut().redo();
            self.changed();
        }
    }

    /// What the user has made of the picture. Ends typing, so that the text is included.
    pub fn drawing(&self) -> Version {
        self.finish_typing(true);
        self.ivars().drawing.borrow().version().clone()
    }

    fn edit_text(&self, index: usize) {
        let mark = self.ivars().drawing.borrow().marks()[index].clone();
        self.select(Some(index));
        self.start_typing(mark, Some(index));
    }

    fn start_typing(&self, mark: Mark, index: Option<usize>) {
        let field = NSTextField::textFieldWithString(
            &objc2_foundation::NSString::from_str(&mark.text),
            self.mtm(),
        );
        field.setPlaceholderString(Some(ns_string!("Type, then press Return")));
        field.setBezeled(false);
        field.setBordered(false);
        field.setDrawsBackground(false);
        // SAFETY: the field does not outlive this view, which is its superview.
        unsafe { field.setDelegate(Some(ProtocolObject::from_ref(self))) };
        let typing = Typing {
            field: field.clone(),
            mark,
            index,
        };
        self.show_style(&typing);
        self.ivars().typing.replace(Some(typing));
        self.addSubview(&field);
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(&field));
        }
        self.changed();
    }

    /// Makes the text field look like the mark it will become.
    fn show_style(&self, typing: &Typing) {
        let Typing { field, mark, .. } = typing;
        let origin = mark.origin();
        field.setFont(Some(&NSFont::boldSystemFontOfSize(mark.style.font_size())));
        field.setTextColor(Some(&color(mark.style.color, 1.0)));
        field.sizeToFit();
        let width = (self.bounds().size.width - origin.x).max(240.0);
        // A text field insets its text by two points; line it up with where it will be drawn.
        field.setFrame(CGRect::new(
            CGPoint::new(origin.x - 2.0, origin.y),
            CGSize::new(width, field.frame().size.height),
        ));
    }

    /// Ends typing and keeps or drops the text. Returns whether text was being typed.
    fn finish_typing(&self, keep: bool) -> bool {
        // Taken first: removing the field ends editing, which calls this again.
        let typing = self.ivars().typing.take();
        let Some(Typing {
            field,
            mut mark,
            index,
        }) = typing
        else {
            return false;
        };
        mark.text = field.stringValue().to_string();
        field.removeFromSuperview();
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(self));
        }
        if keep {
            let mut drawing = self.ivars().drawing.borrow_mut();
            match index {
                None if mark.is_accidental() => {}
                None => drawing.add(mark),
                // Emptied on purpose.
                Some(index) if mark.is_accidental() => drawing.remove(index),
                Some(index) => {
                    let old = &drawing.marks()[index];
                    if (&old.text, old.style) != (&mark.text, mark.style) {
                        drawing.change(|marks| marks[index] = mark);
                    }
                }
            }
        }
        self.changed();
        true
    }
}

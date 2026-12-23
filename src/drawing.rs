//! Drawing on a capture: the marks, how they are painted, and the view the user draws in.
//!
//! Marks are kept apart from the picture until it is exported, so undo never loses pixels. The
//! same code paints them on screen and into the exported picture.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSControl, NSControlTextEditingDelegate, NSCursor, NSEvent, NSFont,
    NSFontAttributeName, NSForegroundColorAttributeName, NSGraphicsContext, NSLineCapStyle,
    NSLineJoinStyle, NSStringDrawing, NSTextField, NSTextFieldDelegate, NSTextView, NSView,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGContext, CGImage, CGRectContainsPoint, CGRectInset, CGRectIntegral, CGRectIntersectsRect,
    CGRectStandardize, CGRectUnion,
};
use objc2_foundation::{NSDictionary, NSNotification, NSString, ns_string};

use crate::capture::{bitmap_context, to_image};
use crate::look::{Color, color};
use crate::stitch::Frame;

/// Keys for no tool, then for each tool in the order of the variants, and Esc.
pub const TOOL_KEYS: &str = "varpth\u{1b}";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Arrow,
    Rectangle,
    Pen,
    Text,
    /// A solid box that replaces what is under it.
    Hide,
}

/// What new marks look like.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub color: Color,
    /// Line width in points. Text scales with it.
    pub width: f64,
}

impl Style {
    fn font_size(self) -> f64 {
        10.0 + self.width * 3.0
    }
}

/// One thing the user drew, in points from the top left of the picture.
#[derive(Clone, Debug)]
pub struct Mark {
    tool: Tool,
    style: Style,
    /// Every point for the pen, start and end for shapes, the top left corner for text.
    points: Vec<CGPoint>,
    text: String,
}

impl Mark {
    fn new(tool: Tool, style: Style, start: CGPoint) -> Self {
        Self {
            tool,
            style,
            points: vec![start],
            text: String::new(),
        }
    }

    fn ends(&self) -> (CGPoint, CGPoint) {
        (self.points[0], self.points[self.points.len() - 1])
    }

    fn drag_to(&mut self, point: CGPoint) {
        if self.tool != Tool::Pen {
            self.points.truncate(1);
        }
        self.points.push(point);
    }

    /// The rectangle between start and end.
    fn rect(&self) -> CGRect {
        let (a, b) = self.ends();
        CGRectStandardize(CGRect::new(a, CGSize::new(b.x - a.x, b.y - a.y)))
    }

    /// Too small to have been meant. A single dot with the pen is fine.
    fn is_accidental(&self) -> bool {
        let size = self.rect().size;
        match self.tool {
            Tool::Pen => false,
            Tool::Text => self.text.trim().is_empty(),
            Tool::Arrow => size.width.hypot(size.height) < 4.0,
            Tool::Rectangle | Tool::Hide => size.width < 3.0 || size.height < 3.0,
        }
    }

    /// Everything the mark can touch, to know what to redraw.
    fn bounds(&self) -> CGRect {
        if self.tool == Tool::Text {
            let size = with_text(self, |text, attributes| {
                // SAFETY: the attributes have the documented types.
                unsafe { text.sizeWithAttributes(Some(attributes)) }
            });
            return CGRectInset(CGRect::new(self.points[0], size), -4.0, -4.0);
        }
        let all = self.points.iter().fold(self.rect(), |all, &p| {
            CGRectUnion(all, CGRect::new(p, CGSize::ZERO))
        });
        // Enough for half a line and for the head of an arrow.
        let margin = self.style.width * 4.0 + 12.0;
        CGRectInset(all, -margin, -margin)
    }

    /// Paints into the current graphics context, which must have its origin at the top left.
    fn paint(&self) {
        color(self.style.color, 1.0).set();
        let path = NSBezierPath::bezierPath();
        path.setLineWidth(self.style.width);
        path.setLineCapStyle(NSLineCapStyle::Round);
        path.setLineJoinStyle(NSLineJoinStyle::Round);
        match self.tool {
            Tool::Text => with_text(self, |text, attributes| {
                // SAFETY: the attributes have the documented types.
                unsafe { text.drawAtPoint_withAttributes(self.points[0], Some(attributes)) };
            }),
            Tool::Hide => {
                NSColor::blackColor().set();
                // Whole points, so no edge pixel is only partly covered.
                NSBezierPath::bezierPathWithRect(CGRectIntegral(self.rect())).fill();
            }
            Tool::Rectangle => {
                let (min, max) = (self.rect().min(), self.rect().max());
                path.moveToPoint(min);
                path.lineToPoint(CGPoint::new(max.x, min.y));
                path.lineToPoint(max);
                path.lineToPoint(CGPoint::new(min.x, max.y));
                path.closePath();
                path.stroke();
            }
            Tool::Pen => {
                path.moveToPoint(self.points[0]);
                for &point in &self.points {
                    path.lineToPoint(point);
                }
                path.stroke();
            }
            Tool::Arrow => {
                let (start, tip) = self.ends();
                let (dx, dy) = (tip.x - start.x, tip.y - start.y);
                let length = dx.hypot(dy).max(1.0);
                let (ux, uy) = (dx / length, dy / length);
                let head = (self.style.width * 3.0 + 8.0).min(length);
                let neck = CGPoint::new(tip.x - ux * head, tip.y - uy * head);
                path.moveToPoint(start);
                path.lineToPoint(neck);
                path.stroke();
                let half = head * 0.55;
                let triangle = NSBezierPath::bezierPath();
                triangle.moveToPoint(tip);
                triangle.lineToPoint(CGPoint::new(neck.x - uy * half, neck.y + ux * half));
                triangle.lineToPoint(CGPoint::new(neck.x + uy * half, neck.y - ux * half));
                triangle.closePath();
                triangle.fill();
            }
        }
    }
}

/// Calls `f` with the text of a mark and the attributes it is drawn with.
fn with_text<R>(
    mark: &Mark,
    f: impl FnOnce(&NSString, &NSDictionary<NSString, AnyObject>) -> R,
) -> R {
    let color = color(mark.style.color, 1.0);
    let font = NSFont::boldSystemFontOfSize(mark.style.font_size());
    // SAFETY: the keys are constant strings.
    let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    let values: [&AnyObject; 2] = [&font, &color];
    f(
        &NSString::from_str(&mark.text),
        &NSDictionary::from_slices(&keys, &values),
    )
}

/// The marks on a picture, with undo and redo.
#[derive(Default)]
pub struct Drawing {
    marks: Vec<Mark>,
    undone: Vec<Mark>,
    /// Changes with every edit, to tell whether the marks were exported.
    revision: usize,
}

impl Drawing {
    fn add(&mut self, mark: Mark) {
        self.marks.push(mark);
        self.undone.clear();
        self.revision += 1;
    }

    /// Returns the mark that disappeared.
    fn undo(&mut self) -> Option<&Mark> {
        self.undone.push(self.marks.pop()?);
        self.revision += 1;
        self.undone.last()
    }

    /// Returns the mark that came back.
    fn redo(&mut self) -> Option<&Mark> {
        self.marks.push(self.undone.pop()?);
        self.revision += 1;
        self.marks.last()
    }
}

/// The picture with the marks painted into its pixels. Slow for large pictures, so call it from a
/// worker thread.
pub fn flatten(frame: &Arc<Frame>, scale: f64, marks: &[Mark]) -> Result<Arc<Frame>, String> {
    if marks.is_empty() {
        return Ok(frame.clone());
    }
    let (width, height) = (frame.width, frame.height);
    let mut data = frame.data.clone();
    {
        let context =
            bitmap_context(&mut data, width, height).ok_or("There is not enough memory.")?;
        // From pixels at the bottom left to points at the top left.
        CGContext::translate_ctm(Some(&context), 0.0, height as f64);
        CGContext::scale_ctm(Some(&context), scale, -scale);
        let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(&context, true);
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&graphics));
        marks.iter().for_each(Mark::paint);
        NSGraphicsContext::restoreGraphicsState_class();
    }
    Ok(Arc::new(Frame {
        width,
        height,
        data,
    }))
}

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

pub struct PictureIvars {
    frame: Arc<Frame>,
    scale: f64,
    tool: Cell<Option<Tool>>,
    style: Cell<Style>,
    drawing: RefCell<Drawing>,
    /// The mark being dragged.
    current: RefCell<Option<Mark>>,
    /// The text being typed, with the mark it will become.
    typing: RefCell<Option<(Retained<NSTextField>, Mark)>>,
}

define_class!(
    // SAFETY: NSView allows subclassing, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PictureIvars]
    #[name = "JhotpotPictureView"]
    /// Shows a picture and lets the user draw on it.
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
            let current = ivars.current.borrow();
            for mark in drawing.marks.iter().chain(current.as_ref()) {
                if CGRectIntersectsRect(mark.bounds(), dirty) {
                    mark.paint();
                }
            }
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            match self.ivars().tool.get() {
                Some(Tool::Text) => {
                    self.addCursorRect_cursor(self.visibleRect(), &NSCursor::IBeamCursor());
                }
                Some(_) => {
                    self.addCursorRect_cursor(self.visibleRect(), &NSCursor::crosshairCursor());
                }
                None => {}
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            // The preview handles these, as the delegate of the window. The rest scrolls.
            let key = event.charactersIgnoringModifiers();
            let key = key.filter(|key| TOOL_KEYS.contains(&key.to_string().to_lowercase()));
            // SAFETY: the action takes an object, and the key is a string.
            let handled = key.is_some_and(|key| unsafe {
                self.tryToPerform_with(sel!(chooseToolWithKey:), Some(&key))
            });
            if !handled {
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
            let Some(tool) = ivars.tool.get() else { return };
            let mark = Mark::new(tool, ivars.style.get(), self.location(event));
            if tool == Tool::Text {
                return self.start_typing(mark);
            }
            self.setNeedsDisplayInRect(mark.bounds());
            ivars.current.replace(Some(mark));
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let mut current = self.ivars().current.borrow_mut();
            let Some(mark) = current.as_mut() else { return };
            let before = mark.bounds();
            mark.drag_to(self.location(event));
            let changed = CGRectUnion(before, mark.bounds());
            // Scrolling can draw at once, which needs the mark.
            drop(current);
            self.setNeedsDisplayInRect(changed);
            let pointer = self.convertPoint_fromView(event.locationInWindow(), None);
            if !CGRectContainsPoint(self.visibleRect(), pointer) {
                self.autoscroll(event);
            }
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _: &NSEvent) {
            let mark = self.ivars().current.take();
            if let Some(mark) = mark {
                self.setNeedsDisplayInRect(mark.bounds());
                if !mark.is_accidental() {
                    self.ivars().drawing.borrow_mut().add(mark);
                }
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
            tool: Cell::new(None),
            style: Cell::new(style),
            drawing: RefCell::default(),
            current: RefCell::default(),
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

    /// Pointer position, limited to the picture.
    fn location(&self, event: &NSEvent) -> CGPoint {
        let p = self.convertPoint_fromView(event.locationInWindow(), None);
        let size = self.bounds().size;
        CGPoint::new(p.x.clamp(0.0, size.width), p.y.clamp(0.0, size.height))
    }

    /// `None` puts the tools away.
    pub fn set_tool(&self, tool: Option<Tool>) {
        self.finish_typing(true);
        self.ivars().tool.set(tool);
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self);
        }
    }

    pub fn has_tool(&self) -> bool {
        self.ivars().tool.get().is_some()
    }

    pub fn can_undo(&self) -> bool {
        self.ivars().typing.borrow().is_some() || !self.ivars().drawing.borrow().marks.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.ivars().drawing.borrow().undone.is_empty()
    }

    pub fn set_style(&self, style: Style) {
        self.finish_typing(true);
        self.ivars().style.set(style);
    }

    /// Undoes the last mark, or drops the text being typed.
    pub fn undo(&self) {
        if !self.finish_typing(false) {
            self.redraw(self.ivars().drawing.borrow_mut().undo());
        }
    }

    pub fn redo(&self) {
        if !self.finish_typing(true) {
            self.redraw(self.ivars().drawing.borrow_mut().redo());
        }
    }

    fn redraw(&self, mark: Option<&Mark>) {
        if let Some(mark) = mark {
            self.setNeedsDisplayInRect(mark.bounds());
        }
    }

    /// The marks to export, with the revision they belong to. Text being typed is included.
    pub fn marks(&self) -> (Vec<Mark>, usize) {
        self.finish_typing(true);
        let drawing = self.ivars().drawing.borrow();
        (drawing.marks.clone(), drawing.revision)
    }

    /// Whether there are marks that are not part of the export of `exported`.
    pub fn has_unsaved_marks(&self, exported: usize) -> bool {
        self.finish_typing(true);
        let drawing = self.ivars().drawing.borrow();
        !drawing.marks.is_empty() && drawing.revision != exported
    }

    fn start_typing(&self, mark: Mark) {
        let origin = mark.points[0];
        let field = NSTextField::textFieldWithString(ns_string!(""), self.mtm());
        field.setFont(Some(&NSFont::boldSystemFontOfSize(mark.style.font_size())));
        field.setTextColor(Some(&color(mark.style.color, 1.0)));
        field.setPlaceholderString(Some(ns_string!("Type, then press Return")));
        field.setBezeled(false);
        field.setBordered(false);
        field.setDrawsBackground(false);
        field.sizeToFit();
        let width = (self.bounds().size.width - origin.x).max(240.0);
        // A text field insets its text by two points; line it up with where it will be drawn.
        field.setFrame(CGRect::new(
            CGPoint::new(origin.x - 2.0, origin.y),
            CGSize::new(width, field.frame().size.height),
        ));
        // SAFETY: the field does not outlive this view, which is its superview.
        unsafe { field.setDelegate(Some(ProtocolObject::from_ref(self))) };
        self.addSubview(&field);
        self.ivars().typing.replace(Some((field.clone(), mark)));
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(&field));
        }
    }

    /// Ends typing and keeps or drops the text. Returns whether text was being typed.
    fn finish_typing(&self, keep: bool) -> bool {
        // Taken first: removing the field ends editing, which calls this again.
        let Some((field, mut mark)) = self.ivars().typing.take() else {
            return false;
        };
        mark.text = field.stringValue().to_string();
        field.removeFromSuperview();
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(self));
        }
        if keep && !mark.is_accidental() {
            self.setNeedsDisplayInRect(mark.bounds());
            self.ivars().drawing.borrow_mut().add(mark);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Style = Style {
        color: (1.0, 0.0, 0.0),
        width: 4.0,
    };
    const SCALE: f64 = 2.0;

    /// A grey picture of 100 by 80 points.
    fn picture() -> Arc<Frame> {
        let (width, height) = (200, 160);
        let data = [128, 128, 128, 255].repeat(width * height);
        Arc::new(Frame {
            width,
            height,
            data,
        })
    }

    fn mark(tool: Tool, points: &[(f64, f64)]) -> Mark {
        let mut points = points.iter().map(|&(x, y)| CGPoint::new(x, y));
        let mut mark = Mark::new(tool, RED, points.next().unwrap());
        points.for_each(|p| mark.drag_to(p));
        mark
    }

    /// Blue, green and red at a position in points.
    fn pixel(frame: &Frame, x: f64, y: f64) -> [u8; 3] {
        let i = (x * SCALE) as usize * 4;
        frame.row((y * SCALE) as usize)[i..i + 3]
            .try_into()
            .unwrap()
    }

    const GREY: [u8; 3] = [128; 3];

    fn is_red([b, g, r]: [u8; 3]) -> bool {
        r > 240 && g < 60 && b < 60
    }

    #[test]
    fn hide_replaces_every_pixel_and_nothing_else() {
        let original = picture();
        let hidden = mark(Tool::Hide, &[(50.3, 30.2), (20.0, 10.0)]);
        let out = flatten(&original, SCALE, &[hidden]).unwrap();
        for y in 0..out.height {
            for x in 0..out.width {
                let inside = (40..102).contains(&x) && (20..62).contains(&y);
                let expected = if inside { [0; 3] } else { GREY };
                assert_eq!(out.row(y)[x * 4..x * 4 + 3], expected, "{x}, {y}");
            }
        }
        // The original stays as it was, for undo.
        assert_eq!(pixel(&original, 30.0, 20.0), GREY);
    }

    #[test]
    fn shapes_are_drawn_where_they_were_dragged() {
        let rectangle = mark(Tool::Rectangle, &[(10.0, 10.0), (60.0, 40.0)]);
        let out = flatten(&picture(), SCALE, &[rectangle]).unwrap();
        assert!(is_red(pixel(&out, 10.0, 25.0)) && is_red(pixel(&out, 35.0, 40.0)));
        assert_eq!(pixel(&out, 35.0, 25.0), GREY);
        assert_eq!(pixel(&out, 35.0, 70.0), GREY);

        let arrow = mark(Tool::Arrow, &[(10.0, 70.0), (90.0, 70.0)]);
        let out = flatten(&picture(), SCALE, &[arrow]).unwrap();
        assert!(is_red(pixel(&out, 15.0, 70.0)) && is_red(pixel(&out, 86.0, 70.0)));
        // The head is wider than the line, and only at the end.
        assert!(is_red(pixel(&out, 74.0, 64.0)));
        assert_eq!(pixel(&out, 15.0, 64.0), GREY);

        let pen = mark(Tool::Pen, &[(5.0, 5.0), (50.0, 5.0), (50.0, 60.0)]);
        let out = flatten(&picture(), SCALE, &[pen]).unwrap();
        assert!(is_red(pixel(&out, 25.0, 5.0)) && is_red(pixel(&out, 50.0, 30.0)));
        assert_eq!(pixel(&out, 25.0, 30.0), GREY);
    }

    #[test]
    fn text_is_upright_and_inside_its_bounds() {
        let mut text = mark(Tool::Text, &[(10.0, 20.0)]);
        text.text = "L".into();
        let bounds = text.bounds();
        let out = flatten(&picture(), SCALE, &[text]).unwrap();
        let red: Vec<(usize, usize)> = (0..out.height)
            .flat_map(|y| (0..out.width).map(move |x| (x, y)))
            .filter(|&(x, y)| is_red(out.row(y)[x * 4..x * 4 + 3].try_into().unwrap()))
            .collect();
        assert!(!red.is_empty());
        let inside = |v: usize, min: f64, max: f64| (min..=max).contains(&(v as f64 / SCALE));
        assert!(red.iter().all(|&(x, y)| {
            inside(x, bounds.min().x, bounds.max().x) && inside(y, bounds.min().y, bounds.max().y)
        }));
        // An upright L is widest at the bottom.
        let count = |row: usize| red.iter().filter(|&&(_, y)| y == row).count();
        let (top, bottom) = (red[0].1, red[red.len() - 1].1);
        assert!(count(bottom - 1) > count(top + 1));
    }

    #[test]
    fn undo_and_redo() {
        let mut drawing = Drawing::default();
        assert!(drawing.undo().is_none() && drawing.redo().is_none());
        drawing.add(mark(Tool::Pen, &[(1.0, 1.0)]));
        drawing.add(mark(Tool::Arrow, &[(1.0, 1.0), (9.0, 9.0)]));
        assert_eq!(drawing.undo().unwrap().tool, Tool::Arrow);
        assert_eq!(drawing.redo().unwrap().tool, Tool::Arrow);
        drawing.undo();
        let before = drawing.revision;
        drawing.add(mark(Tool::Hide, &[(1.0, 1.0), (9.0, 9.0)]));
        assert_ne!(drawing.revision, before);
        // A new mark ends what could be redone.
        assert!(drawing.redo().is_none());
        assert_eq!(drawing.marks.len(), 2);
    }

    #[test]
    fn clicks_without_a_drag_leave_nothing() {
        for tool in [Tool::Arrow, Tool::Rectangle, Tool::Hide, Tool::Text] {
            assert!(mark(tool, &[(5.0, 5.0), (6.0, 6.0)]).is_accidental());
        }
        assert!(!mark(Tool::Pen, &[(5.0, 5.0)]).is_accidental());
        assert!(!mark(Tool::Arrow, &[(5.0, 5.0), (30.0, 5.0)]).is_accidental());
    }
}

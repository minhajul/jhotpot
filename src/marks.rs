//! The marks a user can draw on a capture: what they are, how they are painted and changed, and
//! undo. The same code paints them on screen and into the exported picture.

use std::sync::Arc;

use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSBezierPath, NSColor, NSFont, NSFontAttributeName, NSForegroundColorAttributeName,
    NSGraphicsContext, NSLineCapStyle, NSLineJoinStyle, NSStringDrawing,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGContext, CGRectContainsPoint, CGRectInset, CGRectIntegral, CGRectStandardize, CGRectUnion,
};
use objc2_foundation::{NSDictionary, NSString};

use crate::capture::{PixelRect, bitmap_context};
use crate::look::{Color, color};
use crate::stitch::Frame;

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
    pub fn font_size(self) -> f64 {
        10.0 + self.width * 3.0
    }
}

/// One thing the user drew, in points from the top left of the picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub tool: Tool,
    pub style: Style,
    /// Every point for the pen, start and end for shapes, the top left corner for text.
    points: Vec<CGPoint>,
    pub text: String,
}

impl Mark {
    pub fn new(tool: Tool, style: Style, start: CGPoint) -> Self {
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

    pub fn drag_to(&mut self, point: CGPoint) {
        if self.tool != Tool::Pen {
            self.points.truncate(1);
        }
        self.points.push(point);
    }

    /// The top left corner of a text.
    pub fn origin(&self) -> CGPoint {
        self.points[0]
    }

    pub fn move_by(&mut self, dx: f64, dy: f64) {
        for point in &mut self.points {
            point.x += dx;
            point.y += dy;
        }
    }

    /// Where the mark can be taken to change its shape.
    pub fn handles(&self) -> Vec<CGPoint> {
        match self.tool {
            Tool::Arrow => vec![self.ends().0, self.ends().1],
            Tool::Rectangle | Tool::Hide => {
                let (min, max) = (self.rect().min(), self.rect().max());
                vec![
                    min,
                    CGPoint::new(max.x, min.y),
                    max,
                    CGPoint::new(min.x, max.y),
                ]
            }
            Tool::Pen | Tool::Text => Vec::new(),
        }
    }

    /// Moves one of the handles. The opposite end or corner stays. Returns the number that the
    /// handle has from now on.
    pub fn move_handle(&mut self, handle: usize, to: CGPoint, constrained: bool) -> usize {
        let handles = self.handles();
        let count = handles.len();
        let fixed = handles[(handle + count / 2) % count];
        let to = if constrained {
            constrain(self.tool, fixed, to)
        } else {
            to
        };
        self.points = if self.tool == Tool::Arrow && handle == 0 {
            vec![to, fixed]
        } else {
            vec![fixed, to]
        };
        if self.tool == Tool::Arrow {
            return handle;
        }
        // A corner that was dragged past the opposite one is another corner now.
        let near = |p: &CGPoint| (p.x - to.x).abs() < 1e-6 && (p.y - to.y).abs() < 1e-6;
        self.handles().iter().position(near).unwrap_or(handle)
    }

    /// Whether a point is on the mark itself, with some `slack` around lines.
    pub fn is_hit(&self, p: CGPoint, slack: f64) -> bool {
        let reach = slack + self.style.width / 2.0;
        let near = |a, b| distance_to_line(p, a, b) <= reach;
        match self.tool {
            Tool::Text => CGRectContainsPoint(self.bounds(), p),
            Tool::Hide => CGRectContainsPoint(CGRectInset(self.rect(), -slack, -slack), p),
            Tool::Rectangle => {
                let corners = self.handles();
                (0..4).any(|i| near(corners[i], corners[(i + 1) % 4]))
            }
            Tool::Pen if self.points.len() == 1 => near(self.points[0], self.points[0]),
            Tool::Pen | Tool::Arrow => self.points.windows(2).any(|pair| near(pair[0], pair[1])),
        }
    }

    /// Whether a point is inside the outline of a rectangle.
    fn surrounds(&self, p: CGPoint) -> bool {
        self.tool == Tool::Rectangle && CGRectContainsPoint(self.rect(), p)
    }

    /// The rectangle between start and end.
    fn rect(&self) -> CGRect {
        let (a, b) = self.ends();
        between(a, b)
    }

    /// Too small to have been meant. A single dot with the pen is fine.
    pub fn is_accidental(&self) -> bool {
        let size = self.rect().size;
        match self.tool {
            Tool::Pen => false,
            Tool::Text => self.text.trim().is_empty(),
            Tool::Arrow => size.width.hypot(size.height) < 4.0,
            Tool::Rectangle | Tool::Hide => is_tiny(size),
        }
    }

    /// Everything the mark can touch, to know what to redraw.
    pub fn bounds(&self) -> CGRect {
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
    pub fn paint(&self) {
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
                // Curves from the middle of one step to the middle of the next, which rounds off
                // the corners of a quick stroke.
                path.moveToPoint(self.points[0]);
                for pair in self.points.windows(2) {
                    let middle = middle(pair[0], pair[1]);
                    path.curveToPoint_controlPoint(middle, pair[0]);
                }
                path.lineToPoint(self.ends().1);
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

/// Too small to have been meant.
pub fn is_tiny(size: CGSize) -> bool {
    size.width < 3.0 || size.height < 3.0
}

/// The rectangle with two points as opposite corners.
pub fn between(a: CGPoint, b: CGPoint) -> CGRect {
    CGRectStandardize(CGRect::new(a, CGSize::new(b.x - a.x, b.y - a.y)))
}

fn middle(a: CGPoint, b: CGPoint) -> CGPoint {
    CGPoint::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0)
}

fn distance_to_line(p: CGPoint, a: CGPoint, b: CGPoint) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let length = dx * dx + dy * dy;
    let along = if length > 0.0 {
        (((p.x - a.x) * dx + (p.y - a.y) * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p.x - a.x - along * dx).hypot(p.y - a.y - along * dy)
}

/// What Shift does while dragging: straight arrows and square boxes.
pub fn constrain(tool: Tool, start: CGPoint, to: CGPoint) -> CGPoint {
    let (dx, dy) = (to.x - start.x, to.y - start.y);
    match tool {
        Tool::Arrow => {
            let step = std::f64::consts::FRAC_PI_4;
            let angle = (dy.atan2(dx) / step).round() * step;
            let length = dx.hypot(dy);
            CGPoint::new(
                start.x + length * angle.cos(),
                start.y + length * angle.sin(),
            )
        }
        Tool::Rectangle | Tool::Hide => {
            let side = dx.abs().max(dy.abs());
            CGPoint::new(start.x + side.copysign(dx), start.y + side.copysign(dy))
        }
        Tool::Pen | Tool::Text => to,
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

/// What the user has made of a picture at one moment.
#[derive(Clone, Debug, Default)]
pub struct Version {
    /// Different for every version, to tell whether this one was exported.
    pub id: usize,
    pub marks: Vec<Mark>,
    /// The part of the picture to keep, or `None` for all of it.
    pub crop: Option<PixelRect>,
}

impl Version {
    /// Whether nobody could tell the pictures apart.
    pub fn looks_like(&self, other: &Self) -> bool {
        (&self.marks, self.crop) == (&other.marks, other.crop)
    }
}

/// The marks on a picture, with undo and redo. The marks later in the list are on top.
#[derive(Default)]
pub struct Drawing {
    now: Version,
    undo: Vec<Version>,
    redo: Vec<Version>,
    versions: usize,
    selected: Option<usize>,
}

impl Drawing {
    pub fn marks(&self) -> &[Mark] {
        &self.now.marks
    }

    pub fn version(&self) -> &Version {
        &self.now
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn selected_mark(&self) -> Option<&Mark> {
        self.now.marks.get(self.selected?)
    }

    pub fn select(&mut self, index: Option<usize>) {
        self.selected = index;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Makes a change that can be undone.
    pub fn change(&mut self, change: impl FnOnce(&mut Vec<Mark>)) {
        let before = self.now.clone();
        change(&mut self.now.marks);
        self.finish_change(before);
    }

    pub fn set_crop(&mut self, crop: Option<PixelRect>) {
        if crop != self.now.crop {
            let before = self.now.clone();
            self.now.crop = crop;
            self.finish_change(before);
        }
    }

    /// Adds a mark on top and selects it.
    pub fn add(&mut self, mark: Mark) {
        self.change(|marks| marks.push(mark));
        self.selected = Some(self.now.marks.len() - 1);
    }

    pub fn remove(&mut self, index: usize) {
        self.change(|marks| drop(marks.remove(index)));
        self.selected = None;
    }

    pub fn undo(&mut self) {
        if let Some(version) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.now, version));
            self.selected = None;
        }
    }

    pub fn redo(&mut self) {
        if let Some(version) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.now, version));
            self.selected = None;
        }
    }

    /// The top mark at a point. A rectangle can also be taken by its inside, if there is nothing
    /// else and `inside` allows it.
    pub fn mark_at(&self, p: CGPoint, slack: f64, inside: bool) -> Option<usize> {
        let marks = &self.now.marks;
        let hit = marks.iter().rposition(|mark| mark.is_hit(p, slack));
        hit.or_else(|| marks.iter().rposition(|mark| inside && mark.surrounds(p)))
    }

    /// Starts a change that happens in many small steps but is undone at once.
    pub fn start_change(&self) -> Before {
        Before(self.now.clone())
    }

    /// For the steps of such a change.
    pub fn mark_mut(&mut self, index: usize) -> &mut Mark {
        &mut self.now.marks[index]
    }

    pub fn end_change(&mut self, before: Before) {
        // Made so small that it cannot be seen any more.
        if let Some(index) = self.selected
            && self.now.marks[index].is_accidental()
        {
            self.now.marks.remove(index);
            self.selected = None;
        }
        self.finish_change(before.0);
    }

    fn finish_change(&mut self, before: Version) {
        self.versions += 1;
        self.now.id = self.versions;
        self.undo.push(before);
        self.redo.clear();
    }
}

/// The drawing before a change that is still going on.
pub struct Before(Version);

/// The part of the picture to keep, with the marks painted into its pixels. Slow for large pictures, so call it from a
/// worker thread.
pub fn flatten(frame: &Arc<Frame>, scale: f64, drawing: &Version) -> Result<Arc<Frame>, String> {
    let Version { marks, crop, .. } = drawing;
    let part = crop.map(|c| frame.crop(c.x, c.y, c.width, c.height));
    if marks.is_empty() {
        return Ok(part.map_or(frame.clone(), Arc::new));
    }
    let (x, y) = crop.map_or((0.0, 0.0), |c| (c.x as f64, c.y as f64));
    let Frame {
        width,
        height,
        mut data,
    } = part.unwrap_or_else(|| Frame {
        data: frame.data.clone(),
        ..**frame
    });
    {
        let context =
            bitmap_context(&mut data, width, height).ok_or("There is not enough memory.")?;
        // From pixels at the bottom left to points at the top left.
        CGContext::translate_ctm(Some(&context), -x, height as f64 + y);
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

    fn drawn(marks: &[Mark], crop: Option<PixelRect>) -> Version {
        Version {
            id: 1,
            marks: marks.to_vec(),
            crop,
        }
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
        let out = flatten(&original, SCALE, &drawn(&[hidden], None)).unwrap();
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
    fn a_crop_keeps_its_part_with_the_marks_in_place() {
        let marks = [
            mark(Tool::Hide, &[(20.0, 10.0), (50.0, 30.0)]),
            mark(Tool::Rectangle, &[(10.0, 10.0), (90.0, 70.0)]),
        ];
        let all = flatten(&picture(), SCALE, &drawn(&marks, None)).unwrap();
        let (x, y, width, height) = (31, 25, 120, 90);
        let crop = PixelRect {
            x,
            y,
            width,
            height,
        };
        let part = flatten(&picture(), SCALE, &drawn(&marks, Some(crop))).unwrap();
        assert_eq!((part.width, part.height), (width, height));
        assert!(part.data == all.crop(x, y, width, height).data);
        let plain = flatten(&picture(), SCALE, &drawn(&[], Some(crop))).unwrap();
        assert_eq!((plain.width, plain.height), (width, height));
    }

    #[test]
    fn a_crop_can_be_undone() {
        let part = |x| {
            Some(PixelRect {
                x,
                y: 0,
                width: 50,
                height: 50,
            })
        };
        let mut drawing = Drawing::default();
        drawing.set_crop(part(1));
        drawing.set_crop(part(2));
        let version = drawing.version().id;
        drawing.set_crop(part(2));
        assert_eq!(drawing.version().id, version);
        drawing.undo();
        assert_eq!(
            (
                drawing.version().crop,
                drawing.version().looks_like(&Version::default())
            ),
            (part(1), false)
        );
        drawing.undo();
        assert!(drawing.version().looks_like(&Version::default()));
        drawing.redo();
        assert_eq!(drawing.version().crop, part(1));
    }

    #[test]
    fn shapes_are_drawn_where_they_were_dragged() {
        let rectangle = mark(Tool::Rectangle, &[(10.0, 10.0), (60.0, 40.0)]);
        let out = flatten(&picture(), SCALE, &drawn(&[rectangle], None)).unwrap();
        assert!(is_red(pixel(&out, 10.0, 25.0)) && is_red(pixel(&out, 35.0, 40.0)));
        assert_eq!(pixel(&out, 35.0, 25.0), GREY);
        assert_eq!(pixel(&out, 35.0, 70.0), GREY);

        let arrow = mark(Tool::Arrow, &[(10.0, 70.0), (90.0, 70.0)]);
        let out = flatten(&picture(), SCALE, &drawn(&[arrow], None)).unwrap();
        assert!(is_red(pixel(&out, 15.0, 70.0)) && is_red(pixel(&out, 86.0, 70.0)));
        // The head is wider than the line, and only at the end.
        assert!(is_red(pixel(&out, 74.0, 64.0)));
        assert_eq!(pixel(&out, 15.0, 64.0), GREY);

        let pen = mark(Tool::Pen, &[(5.0, 5.0), (50.0, 5.0), (50.0, 60.0)]);
        let out = flatten(&picture(), SCALE, &drawn(&[pen], None)).unwrap();
        assert!(is_red(pixel(&out, 25.0, 5.0)) && is_red(pixel(&out, 50.0, 30.0)));
        assert_eq!(pixel(&out, 25.0, 30.0), GREY);
    }

    #[test]
    fn text_is_upright_and_inside_its_bounds() {
        let mut text = mark(Tool::Text, &[(10.0, 20.0)]);
        text.text = "L".into();
        let bounds = text.bounds();
        let out = flatten(&picture(), SCALE, &drawn(&[text], None)).unwrap();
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

    fn at(x: f64, y: f64) -> CGPoint {
        CGPoint::new(x, y)
    }

    #[test]
    fn undo_and_redo() {
        let mut drawing = Drawing::default();
        drawing.undo();
        drawing.redo();
        assert_eq!((drawing.marks().len(), drawing.version().id), (0, 0));
        drawing.add(mark(Tool::Pen, &[(1.0, 1.0)]));
        drawing.add(mark(Tool::Arrow, &[(1.0, 1.0), (9.0, 9.0)]));
        let exported = drawing.version().id;
        drawing.undo();
        assert_eq!(drawing.marks().len(), 1);
        assert_ne!(drawing.version().id, exported);
        // Back at what was exported, so there is nothing to lose.
        drawing.redo();
        assert_eq!(drawing.version().id, exported);
        assert_eq!(drawing.marks()[1].tool, Tool::Arrow);
        drawing.undo();
        drawing.add(mark(Tool::Hide, &[(1.0, 1.0), (9.0, 9.0)]));
        assert_ne!(drawing.version().id, exported);
        // A new mark ends what could be redone.
        assert!(!drawing.can_redo());
        assert_eq!(drawing.marks().len(), 2);
    }

    #[test]
    fn a_drag_is_undone_in_one_step() {
        let mut drawing = Drawing::default();
        drawing.add(mark(Tool::Arrow, &[(10.0, 10.0), (50.0, 10.0)]));
        let before = drawing.start_change();
        for _ in 0..10 {
            drawing.mark_mut(0).move_by(1.0, 2.0);
        }
        drawing.end_change(before);
        assert_eq!(
            drawing.marks()[0].handles(),
            [at(20.0, 30.0), at(60.0, 30.0)]
        );
        drawing.undo();
        assert_eq!(
            drawing.marks()[0].handles(),
            [at(10.0, 10.0), at(50.0, 10.0)]
        );
        drawing.redo();
        assert_eq!(drawing.marks()[0].origin(), at(20.0, 30.0));
    }

    #[test]
    fn a_box_resized_to_nothing_is_gone() {
        let mut drawing = Drawing::default();
        drawing.add(mark(Tool::Hide, &[(10.0, 10.0), (50.0, 40.0)]));
        let before = drawing.start_change();
        drawing.mark_mut(0).move_handle(2, at(10.0, 10.0), false);
        drawing.end_change(before);
        assert!(drawing.marks().is_empty() && drawing.selected().is_none());
        drawing.undo();
        assert_eq!(drawing.marks().len(), 1);
    }

    #[test]
    fn marks_are_found_where_they_are_visible() {
        let arrow = mark(Tool::Arrow, &[(10.0, 10.0), (50.0, 50.0)]);
        assert!(arrow.is_hit(at(31.0, 29.0), 3.0));
        assert!(!arrow.is_hit(at(45.0, 15.0), 3.0));
        assert!(!arrow.is_hit(at(60.0, 60.0), 3.0));
        let pen = mark(Tool::Pen, &[(10.0, 10.0), (50.0, 10.0), (50.0, 60.0)]);
        assert!(pen.is_hit(at(50.0, 40.0), 3.0) && !pen.is_hit(at(20.0, 40.0), 3.0));
        assert!(mark(Tool::Pen, &[(5.0, 5.0)]).is_hit(at(6.0, 5.0), 3.0));
        let hide = mark(Tool::Hide, &[(10.0, 10.0), (50.0, 50.0)]);
        assert!(hide.is_hit(at(30.0, 30.0), 3.0));
        let rectangle = mark(Tool::Rectangle, &[(10.0, 10.0), (90.0, 70.0)]);
        assert!(rectangle.is_hit(at(90.0, 40.0), 3.0));
        assert!(!rectangle.is_hit(at(50.0, 40.0), 3.0));

        // Inside a rectangle, what is drawn there comes first. The top mark wins otherwise.
        let mut drawing = Drawing::default();
        drawing.add(hide);
        drawing.add(rectangle);
        assert_eq!(drawing.mark_at(at(30.0, 30.0), 3.0, true), Some(0));
        assert_eq!(drawing.mark_at(at(70.0, 60.0), 3.0, true), Some(1));
        assert_eq!(drawing.mark_at(at(70.0, 60.0), 3.0, false), None);
        assert_eq!(drawing.mark_at(at(10.0, 10.0), 3.0, true), Some(1));
    }

    #[test]
    fn handles_change_one_end_or_corner() {
        let mut arrow = mark(Tool::Arrow, &[(10.0, 10.0), (50.0, 10.0)]);
        assert_eq!(arrow.move_handle(0, at(0.0, 30.0), false), 0);
        assert_eq!(arrow.handles(), [at(0.0, 30.0), at(50.0, 10.0)]);
        assert_eq!(arrow.move_handle(1, at(70.0, 70.0), false), 1);
        assert_eq!(arrow.handles(), [at(0.0, 30.0), at(70.0, 70.0)]);

        let mut hide = mark(Tool::Hide, &[(10.0, 10.0), (50.0, 40.0)]);
        // The top right corner, past the bottom left one: it is the bottom left corner then.
        assert_eq!(hide.move_handle(1, at(60.0, 5.0), false), 1);
        assert_eq!(
            hide.rect(),
            CGRect::new(at(10.0, 5.0), CGSize::new(50.0, 35.0))
        );
        assert_eq!(hide.move_handle(1, at(0.0, 80.0), false), 3);
        assert_eq!(
            hide.rect(),
            CGRect::new(at(0.0, 40.0), CGSize::new(10.0, 40.0))
        );
    }

    #[test]
    fn shift_makes_straight_arrows_and_squares() {
        let to = constrain(Tool::Arrow, at(10.0, 10.0), at(60.0, 14.0));
        assert!((to.y - 10.0).abs() < 1e-9 && to.x > 59.0);
        let to = constrain(Tool::Hide, at(10.0, 10.0), at(-20.0, 25.0));
        assert_eq!(to, at(-20.0, 40.0));
        assert_eq!(
            constrain(Tool::Pen, at(0.0, 0.0), at(3.0, 4.0)),
            at(3.0, 4.0)
        );
    }

    #[test]
    fn moved_and_recoloured_text_is_exported_like_that() {
        let mut text = mark(Tool::Text, &[(5.0, 5.0)]);
        text.text = "HHH".into();
        text.style.color = (0.0, 1.0, 0.0);
        text.move_by(20.0, 40.0);
        let out = flatten(&picture(), SCALE, &drawn(std::slice::from_ref(&text), None)).unwrap();
        let green = |[b, g, r]: [u8; 3]| g > 240 && r < 60 && b < 60;
        let found: Vec<usize> = (0..out.height)
            .filter(|&y| {
                out.row(y)
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| green([p[0], p[1], p[2]]))
            })
            .collect();
        assert!(
            found[0] as f64 / SCALE >= 45.0,
            "starts at row {}",
            found[0]
        );
        assert!(!text.is_hit(at(6.0, 10.0), 3.0) && text.is_hit(at(30.0, 52.0), 3.0));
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

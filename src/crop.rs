//! Choosing the part of a picture to keep: what the pointer takes hold of, and what follows from
//! moving it.

use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGRectStandardize;

use crate::capture::PixelRect;
use crate::marks::{Tool, constrain};

/// What is being dragged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Grab {
    /// A new area that starts here.
    New(CGPoint),
    /// One edge or two that meet in a corner. `true` is the right or lower one.
    Edges { x: Option<bool>, y: Option<bool> },
}

/// The edges of `area` within `reach` of a point, if any.
pub fn edges_at(area: CGRect, p: CGPoint, reach: f64) -> Option<Grab> {
    let near = |v: f64, min: f64, max: f64| {
        // In a small area, the nearer one.
        let (a, b) = ((v - min).abs(), (v - max).abs());
        (a.min(b) <= reach).then_some(b < a)
    };
    let within = |v: f64, min: f64, max: f64| (min - reach..=max + reach).contains(&v);
    let (min, max) = (area.min(), area.max());
    if !within(p.x, min.x, max.x) || !within(p.y, min.y, max.y) {
        return None;
    }
    let (x, y) = (near(p.x, min.x, max.x), near(p.y, min.y, max.y));
    (x.is_some() || y.is_some()).then_some(Grab::Edges { x, y })
}

/// The area after dragging to a point. `area` is the one from before. An edge can go past the
/// opposite one.
pub fn drag(area: CGRect, grab: Grab, to: CGPoint, square: bool) -> CGRect {
    let (mut from, mut end) = (area.min(), area.max());
    match grab {
        Grab::New(start) => {
            from = start;
            end = if square {
                constrain(Tool::Rectangle, start, to)
            } else {
                to
            };
        }
        Grab::Edges { x, y } => {
            match x {
                Some(true) => end.x = to.x,
                Some(false) => from.x = to.x,
                None => {}
            }
            match y {
                Some(true) => end.y = to.y,
                Some(false) => from.y = to.y,
                None => {}
            }
        }
    }
    let size = CGSize::new(end.x - from.x, end.y - from.y);
    CGRectStandardize(CGRect::new(from, size))
}

/// The nearest whole pixels in a picture of `width` by `height` pixels.
pub fn to_pixels(area: CGRect, scale: f64, width: usize, height: usize) -> PixelRect {
    let pixel = |v: f64, limit: usize| (v * scale).round().clamp(0.0, limit as f64) as usize;
    let (x, y) = (pixel(area.min().x, width), pixel(area.min().y, height));
    PixelRect {
        x,
        y,
        width: pixel(area.max().x, width) - x,
        height: pixel(area.max().y, height) - y,
    }
}

pub fn to_points(area: PixelRect, scale: f64) -> CGRect {
    let point = |x: usize, y: usize| (x as f64 / scale, y as f64 / scale);
    let ((x, y), (width, height)) = (point(area.x, area.y), point(area.width, area.height));
    CGRect::new(CGPoint::new(x, y), CGSize::new(width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: f64, y: f64, width: f64, height: f64) -> CGRect {
        CGRect::new(CGPoint::new(x, y), CGSize::new(width, height))
    }

    #[test]
    fn takes_the_edge_under_the_pointer() {
        let all = area(10.0, 20.0, 100.0, 5000.0);
        let at = |x, y| edges_at(all, CGPoint::new(x, y), 6.0);
        let edges = |x, y| Some(Grab::Edges { x, y });
        assert_eq!(at(12.0, 2500.0), edges(Some(false), None));
        assert_eq!(at(113.0, 2500.0), edges(Some(true), None));
        assert_eq!(at(60.0, 17.0), edges(None, Some(false)));
        assert_eq!(at(108.0, 5018.0), edges(Some(true), Some(true)));
        assert_eq!(at(60.0, 2500.0), None);
        // In line with an edge, but not on it.
        assert_eq!(at(12.0, 5100.0), None);
    }

    #[test]
    fn dragging_changes_only_what_was_taken() {
        let all = area(0.0, 0.0, 100.0, 200.0);
        let edges = |x, y| Grab::Edges { x, y };
        let to = CGPoint::new(30.0, 40.0);
        let left = drag(all, edges(Some(false), None), to, false);
        assert_eq!(left, area(30.0, 0.0, 70.0, 200.0));
        let corner = drag(all, edges(Some(true), Some(true)), to, false);
        assert_eq!(corner, area(0.0, 0.0, 30.0, 40.0));
        // Past the opposite edge.
        let part = area(50.0, 50.0, 20.0, 20.0);
        let past = drag(part, edges(Some(true), None), to, false);
        assert_eq!(past, area(30.0, 50.0, 20.0, 20.0));
        let new = drag(part, Grab::New(CGPoint::new(60.0, 90.0)), to, false);
        assert_eq!(new, area(30.0, 40.0, 30.0, 50.0));
        let square = drag(part, Grab::New(CGPoint::new(60.0, 90.0)), to, true);
        assert_eq!(square, area(10.0, 40.0, 50.0, 50.0));
    }

    #[test]
    fn pixels_and_points_fit_together() {
        let pixels = to_pixels(area(10.2, 5.4, 20.1, 500.0), 2.0, 300, 200);
        let expected = PixelRect {
            x: 20,
            y: 11,
            width: 41,
            height: 189,
        };
        assert_eq!(pixels, expected);
        assert_eq!(to_pixels(to_points(pixels, 2.0), 2.0, 300, 200), expected);
    }
}

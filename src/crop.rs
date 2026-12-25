//! Choosing the part of a picture to keep: what the pointer takes hold of, and what follows from
//! moving it.

use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGRectInset, CGRectUnion};

use crate::marks::{Tool, between, constrain};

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
    between(from, end)
}

/// What looks different after an area has changed: strips along the edges that moved, `margin` wider
/// than that on each side.
pub fn moved(old: CGRect, new: CGRect, margin: f64) -> Vec<CGRect> {
    let all = CGRectInset(CGRectUnion(old, new), -margin, -margin);
    let strip =
        |a: f64, b: f64| (a != b).then(|| (a.min(b) - margin, (a - b).abs() + 2.0 * margin));
    let sideways = [(old.min().x, new.min().x), (old.max().x, new.max().x)];
    let sideways = sideways.into_iter().filter_map(|(a, b)| strip(a, b));
    let sideways = sideways.map(|(x, width)| {
        let size = CGSize::new(width, all.size.height);
        CGRect::new(CGPoint::new(x, all.origin.y), size)
    });
    let up_down = [(old.min().y, new.min().y), (old.max().y, new.max().y)];
    let up_down = up_down.into_iter().filter_map(|(a, b)| strip(a, b));
    let up_down = up_down.map(|(y, height)| {
        let size = CGSize::new(all.size.width, height);
        CGRect::new(CGPoint::new(all.origin.x, y), size)
    });
    sideways.chain(up_down).collect()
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
    fn only_what_moved_is_drawn_again() {
        let old = area(10.0, 10.0, 100.0, 1000.0);
        assert!(moved(old, old, 5.0).is_empty());
        let left = area(30.0, 10.0, 80.0, 1000.0);
        assert_eq!(moved(old, left, 5.0), [area(5.0, 5.0, 30.0, 1010.0)]);
        let corner = area(10.0, 10.0, 90.0, 990.0);
        let expected = [area(95.0, 5.0, 20.0, 1010.0), area(5.0, 995.0, 110.0, 20.0)];
        assert_eq!(moved(old, corner, 5.0), expected);
    }
}

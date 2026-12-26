//! Removes the scrollbar that macOS shows over a page while it scrolls. Otherwise every picture adds
//! a piece of it to the right edge of the joined page.
//!
//! Pure Rust, no macOS dependencies.

use std::ops::Range;

use crate::stitch::Frame;

/// Width in points of the strip on the right that is searched.
const STRIP: usize = 16;

/// Paints over the scrollbar with the colours next to it. `strip` is the width in pixels of the part
/// on the right that may show one. Does nothing without something that clearly is one.
pub fn hide(frame: &mut Frame, strip: usize) {
    if frame.width < 4 * strip || strip < STRIP {
        return;
    }
    let point = strip / STRIP;
    // Some pages have a faint pattern in the background.
    let found = find(frame, strip, point, 0).or_else(|| find(frame, strip, point, 12));
    let Some((rows, columns)) = found else {
        return;
    };
    // The ends are round, so they are narrower than the rest.
    let round = columns.len() / 2 + 2 * point;
    let rows = rows.start.saturating_sub(round)..(rows.end + round).min(frame.height);
    // One pixel more on each side, where it may be blurred.
    let (left, right) = (columns.start - 2, (columns.end + 1).min(frame.width - 1));
    let stride = frame.width * 4;
    for y in rows {
        let row = &mut frame.data[y * stride..(y + 1) * stride];
        let (from, to) = (pixel(row, left), pixel(row, right));
        for x in left + 1..right {
            let mix = |a: u8, b: u8| {
                let (done, all) = (x - left, right - left);
                ((a as usize * (all - done) + b as usize * done) / all) as u8
            };
            for c in 0..3 {
                row[x * 4 + c] = mix(from[c], to[c]);
            }
        }
    }
}

/// Rows and columns of the scrollbar, without its round ends. The background may vary by `noise`.
fn find(
    frame: &Frame,
    strip: usize,
    point: usize,
    noise: u8,
) -> Option<(Range<usize>, Range<usize>)> {
    let bars: Vec<_> = (0..frame.height)
        .map(|y| bar(frame.row(y), strip, point, noise))
        .collect();
    // The longest run of rows with the same bar. Some rows may have something else next to it.
    let mut best: Option<(Range<usize>, Range<usize>, usize)> = None;
    let mut run: Option<(Range<usize>, Range<usize>, usize)> = None;
    for (y, bar) in bars.iter().enumerate() {
        let Some(bar) = bar else { continue };
        run = match run.take() {
            Some((rows, columns, count)) if *bar == columns && y - rows.end <= 8 * point => {
                Some((rows.start..y + 1, columns, count + 1))
            }
            _ => Some((y..y + 1, bar.clone(), 1)),
        };
        let count = |run: &Option<(_, _, usize)>| run.as_ref().map_or(0, |run| run.2);
        if count(&run) > count(&best) {
            best.clone_from(&run);
        }
    }
    let (rows, columns, count) = best?;
    // Shorter ones do not exist, and one from top to bottom would be part of the page.
    if count < 10 * point || count * 10 < rows.len() * 6 || rows.len() + 2 * point > frame.height {
        return None;
    }
    Some((extend(frame, rows, &columns, point), columns))
}

/// The bar in a row, if the row is plain on both sides of it: of the right width, not quite at the
/// edge, grey, the same from left to right as from right to left, and with a single colour inside.
fn bar(row: &[u8], strip: usize, point: usize, noise: u8) -> Option<Range<usize>> {
    let width = row.len() / 4;
    let plain = pixel(row, width - 1);
    let same = |x: usize| (0..3).all(|c| row[x * 4 + c].abs_diff(plain[c]) <= 2 + noise);
    let end = (width - strip..width).rev().find(|&x| !same(x))? + 1;
    let start = (width - strip..end - 1)
        .rev()
        .find(|&x| same(x) && same(x - 1))?
        + 1;
    let size = end - start;
    if !(5 * point..=13 * point).contains(&size) || width - end > 5 * point {
        return None;
    }
    let near = |a: [u8; 3], b: [u8; 3], by: u8| (0..3).all(|c| a[c].abs_diff(b[c]) <= by);
    let middle = pixel(row, start + size / 2);
    if near(plain, middle, 4 * noise) {
        return None;
    }
    let symmetric =
        (0..size / 2).all(|i| near(pixel(row, start + i), pixel(row, end - 1 - i), 6 + noise));
    let inside = start + size / 4..end - size / 4;
    (symmetric
        && inside
            .into_iter()
            .all(|x| near(pixel(row, x), middle, 3 + noise))
        && is_shade(plain, middle))
    .then_some(start..end)
}

/// Whether `color` is `plain` with some black or white over it, and not another colour.
fn is_shade(plain: [u8; 3], color: [u8; 3]) -> bool {
    let fits = |over: f64| {
        let part = |c: usize| {
            let (from, to) = (plain[c] as f64, color[c] as f64);
            ((from - over).abs() > 24.0).then_some((to - from) / (over - from))
        };
        let parts: Vec<f64> = (0..3).filter_map(part).collect();
        let (low, high) = parts
            .iter()
            .fold((f64::MAX, f64::MIN), |(l, h), &p| (l.min(p), h.max(p)));
        !parts.is_empty() && low > 0.0 && high - low < 0.12
    };
    fits(0.0) || fits(255.0)
}

/// Follows the bar over pictures and other things that are not plain, as long as it is about as much
/// darker or lighter than what is next to it.
fn extend(frame: &Frame, rows: Range<usize>, columns: &Range<usize>, point: usize) -> Range<usize> {
    let light = |row: &[u8], x: usize| {
        let sum: u32 = pixel(row, x).iter().map(|&v| v as u32).sum();
        sum as f64 / 3.0
    };
    let sides = |y: usize| {
        let row = frame.row(y);
        let right = (columns.end + 1).min(frame.width - 1);
        let beside = (light(row, columns.start - 2) + light(row, right)) / 2.0;
        (beside, light(row, (columns.start + columns.end) / 2))
    };
    let (beside, inside) = sides(rows.start);
    if (beside - inside).abs() < 40.0 {
        return rows;
    }
    let over = if inside < beside { 0.0 } else { 255.0 };
    let strength = (inside - beside) / (over - beside);
    let goes_on = |y: usize| {
        let (beside, inside) = sides(y);
        let expected = beside + (over - beside) * strength;
        (expected - beside).abs() > 12.0 && (expected - inside).abs() < 20.0
    };
    // Reaches the last fitting row that comes without a large gap.
    let follow = |ys: &mut dyn Iterator<Item = usize>, from: usize| {
        let mut last = from;
        for y in ys {
            if goes_on(y) {
                last = y;
            } else if y.abs_diff(last) > 4 * point {
                break;
            }
        }
        last
    };
    let first = follow(&mut (0..rows.start).rev(), rows.start);
    let last = follow(&mut (rows.end..frame.height), rows.end - 1);
    first..last + 1
}

fn pixel(row: &[u8], x: usize) -> [u8; 3] {
    [row[x * 4], row[x * 4 + 1], row[x * 4 + 2]]
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 400;
    const H: usize = 600;
    /// The right 32 pixels of a page with a scrollbar, as macOS draws them on a Retina display:
    /// background, outline, inside. Dark on light, dark on dark, light on dark.
    const LOOKS: [(u8, [u8; 2], u8); 3] = [
        (250, [251, 251], 125),
        (30, [64, 64], 15),
        (30, [29, 24], 143),
    ];

    /// A page of one colour, with lines across it every 40 rows.
    fn page(color: [u8; 3]) -> Frame {
        let line = color.map(|v| v / 2 + 40);
        let row = |y: usize| if y % 40 == 7 { line } else { color };
        let data = (0..H).flat_map(|y| {
            let [b, g, r] = row(y);
            [b, g, r, 255].repeat(W)
        });
        Frame {
            width: W,
            height: H,
            data: data.collect(),
        }
    }

    fn put(frame: &mut Frame, x: usize, y: usize, color: [u8; 3]) {
        frame.data[(y * W + x) * 4..][..3].copy_from_slice(&color);
    }

    /// Puts black or white over a part of the page, with round ends.
    fn cover(
        frame: &mut Frame,
        columns: Range<usize>,
        rows: Range<usize>,
        over: u8,
        strength: f64,
    ) {
        let radius = columns.len() as f64 / 2.0;
        for y in rows.clone() {
            let from_end = (y - rows.start).min(rows.end - 1 - y) as f64 + 0.5;
            let inset = if from_end < radius {
                radius - (radius * radius - (radius - from_end).powi(2)).sqrt()
            } else {
                0.0
            };
            for x in columns.start + inset.round() as usize..columns.end - inset.round() as usize {
                let old = pixel(frame.row(y), x);
                let new = old.map(|v| (v as f64 + (over as f64 - v as f64) * strength) as u8);
                put(frame, x, y, new);
            }
        }
    }

    fn largest_difference(a: &Frame, b: &Frame) -> u8 {
        let pairs = a.data.iter().zip(&b.data);
        pairs.map(|(a, b)| a.abs_diff(*b)).max().unwrap()
    }

    #[test]
    fn removes_what_macos_draws() {
        for (plain, outline, inside) in LOOKS {
            let clean = page([plain; 3]);
            let mut frame = page([plain; 3]);
            for y in (200..340).filter(|y| y % 40 != 7) {
                for (x, value) in (W - 20..W - 2).zip(
                    outline
                        .into_iter()
                        .chain([inside; 14])
                        .chain(outline.into_iter().rev()),
                ) {
                    put(&mut frame, x, y, [value; 3]);
                }
            }
            assert!(largest_difference(&frame, &clean) > 30);
            hide(&mut frame, 32);
            let left = largest_difference(&frame, &clean);
            assert!(left <= 2, "{plain} {inside}: {left}");
        }
    }

    #[test]
    fn removes_it_with_its_round_ends_while_it_fades() {
        for strength in [0.5, 0.25, 0.08] {
            for color in [[252, 250, 248], [120, 60, 30]] {
                let mut frame = page(color);
                cover(&mut frame, W - 18..W - 4, 100..260, 0, strength);
                hide(&mut frame, 32);
                let left = largest_difference(&frame, &page(color));
                assert!(left <= 2, "{strength} {color:?}: {left}");
            }
        }
    }

    #[test]
    fn follows_it_over_a_photo() {
        let photo = |frame: &mut Frame| {
            for y in 300..420 {
                for x in 0..W {
                    let v = 120.0 + 60.0 * (y as f64 / 17.0).sin() + 20.0 * (x as f64 / 23.0).cos();
                    put(frame, x, y, [v as u8, (v * 0.8) as u8, (v * 0.6) as u8]);
                }
            }
        };
        let (mut clean, mut frame) = (page([250; 3]), page([250; 3]));
        photo(&mut clean);
        photo(&mut frame);
        cover(&mut frame, W - 18..W - 4, 200..380, 0, 0.5);
        hide(&mut frame, 32);
        let left = largest_difference(&frame, &clean);
        assert!(left <= 12, "{left}");
    }

    #[test]
    fn removes_it_from_a_faint_pattern() {
        let pattern = |frame: &mut Frame| {
            for y in (0..H).filter(|y| y % 40 != 7) {
                (0..W)
                    .filter(|x| (x + y) % 9 < 2)
                    .for_each(|x| put(frame, x, y, [241; 3]));
            }
        };
        let (mut clean, mut frame) = (page([250; 3]), page([250; 3]));
        pattern(&mut clean);
        pattern(&mut frame);
        cover(&mut frame, W - 18..W - 4, 200..340, 0, 0.5);
        hide(&mut frame, 32);
        let left = largest_difference(&frame, &clean);
        assert!(left <= 10, "{left}");
    }

    #[test]
    fn text_beside_it_stays() {
        let text = |frame: &mut Frame| {
            for y in (210..330).filter(|y| y % 12 < 7) {
                (W - 120..W - 24)
                    .step_by(3)
                    .for_each(|x| put(frame, x, y, [20; 3]));
            }
        };
        let (mut clean, mut frame) = (page([250; 3]), page([250; 3]));
        text(&mut clean);
        text(&mut frame);
        cover(&mut frame, W - 18..W - 4, 200..340, 0, 0.5);
        hide(&mut frame, 32);
        assert!(largest_difference(&frame, &clean) <= 2);
    }

    #[test]
    fn leaves_the_page_alone() {
        type Change = fn(&mut Frame);
        let cases: [(&str, Change); 8] = [
            ("nothing", |_| {}),
            ("a coloured bar", |f| {
                for y in 100..300 {
                    (W - 18..W - 4).for_each(|x| put(f, x, y, [40, 60, 220]));
                }
            }),
            ("a dot", |f| cover(f, W - 18..W - 4, 100..114, 0, 0.5)),
            ("a bar at the edge", |f| {
                cover(f, W - 14..W, 100..300, 0, 0.5)
            }),
            ("a line", |f| cover(f, W - 8..W - 6, 100..300, 0, 0.5)),
            ("a wide box", |f| cover(f, W - 60..W - 4, 100..300, 0, 0.5)),
            ("a stripe over the full height", |f| {
                for y in 0..H {
                    (W - 18..W - 4).for_each(|x| put(f, x, y, [125; 3]));
                }
            }),
            ("text", |f| {
                for y in (0..H).filter(|y| y % 12 < 7) {
                    (0..W - 2).step_by(3).for_each(|x| put(f, x, y, [20; 3]));
                }
            }),
        ];
        for (name, change) in cases {
            let (mut clean, mut frame) = (page([250; 3]), page([250; 3]));
            change(&mut clean);
            change(&mut frame);
            hide(&mut frame, 32);
            assert_eq!(largest_difference(&frame, &clean), 0, "{name}");
        }
    }
}

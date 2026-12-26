//! Generated pages are "scrolled" through a small viewport and the result is compared with the
//! original page, pixel by pixel.

use super::*;

const W: usize = 480;
const VIEW: usize = 400;
const BAR: usize = 16;

/// Small deterministic generator (xorshift), so failures are reproducible.
struct Rng(u64);

impl Rng {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % below
    }
}

fn blank(height: usize) -> Frame {
    Frame {
        width: W,
        height,
        data: vec![255; W * height * 4],
    }
}

fn fill(f: &mut Frame, x: usize, y: usize, w: usize, h: usize, color: [u8; 3]) {
    for row in y..(y + h).min(f.height) {
        for col in x..(x + w).min(f.width) {
            let i = (row * f.width + col) * 4;
            f.data[i..i + 3].copy_from_slice(&color);
        }
    }
}

/// One line of glyph-like blocks, 10 pixels high.
fn text_line(f: &mut Frame, rng: &mut Rng, x0: usize, x1: usize, y: usize) {
    let mut x = x0;
    while x + 8 < x1 {
        for part in 0..5 {
            if rng.next(3) > 0 {
                fill(
                    f,
                    x + rng.next(3),
                    y + part * 2,
                    2 + rng.next(4),
                    2,
                    [40; 3],
                );
            }
        }
        x += if rng.next(6) == 0 { 14 } else { 8 };
    }
}

/// Paragraphs, pictures and small gaps. Large gaps are added by the tests that are about them.
fn page(height: usize, seed: u64) -> Frame {
    let mut rng = Rng(seed);
    let mut f = blank(height);
    let (mut y, mut after_gap) = (12, false);
    while y < height {
        let kind = rng.next(8);
        let gap = kind == 1 && !after_gap;
        after_gap = gap;
        match kind {
            0 => {
                let color = [
                    rng.next(200) as u8,
                    rng.next(200) as u8,
                    rng.next(200) as u8,
                ];
                let width = 200 + rng.next(180);
                fill(&mut f, 30, y, width, 60, color);
                for _ in 0..60 {
                    let (dx, dy) = (rng.next(width - 20), rng.next(56));
                    let shade = [rng.next(255) as u8; 3];
                    fill(&mut f, 30 + dx, y + dy, 20, 4, shade);
                }
                y += 75;
            }
            1 if gap => y += 30,
            _ => {
                let end = 200 + rng.next(240);
                text_line(&mut f, &mut rng, 20, end, y);
                y += 18;
            }
        }
    }
    f
}

fn bar(height: usize, seed: u64, color: [u8; 3]) -> Frame {
    let mut f = blank(height);
    fill(&mut f, 0, 0, W, height, color);
    text_line(&mut f, &mut Rng(seed), 10, 300, height / 2 - 5);
    f
}

fn paste(target: &mut Frame, source: &Frame, y: usize) {
    let stride = target.width * 4;
    target.data[y * stride..y * stride + source.data.len()].copy_from_slice(&source.data);
}

#[derive(Default)]
struct Scene {
    header: Option<Frame>,
    footer: Option<Frame>,
    noise: usize,
}

impl Scene {
    fn view(&self, page: &Frame, y: usize) -> Frame {
        let mut f = blank(VIEW);
        let stride = W * 4;
        f.data
            .copy_from_slice(&page.data[y * stride..(y + VIEW) * stride]);
        if let Some(h) = &self.header {
            paste(&mut f, h, 0);
        }
        if let Some(b) = &self.footer {
            paste(&mut f, b, VIEW - b.height);
        }
        if self.noise > 0 {
            let mut rng = Rng(y as u64 * 7919 + 1);
            for v in &mut f.data {
                let delta = rng.next(self.noise * 2 + 1) as i32 - self.noise as i32;
                *v = (*v as i32 + delta).clamp(0, 255) as u8;
            }
        }
        // The scrollbar thumb moves differently from the content.
        fill(&mut f, W - 10, y * VIEW / page.height, 8, 40, [120; 3]);
        f
    }

    /// What the finished image should look like.
    fn expected(&self, page: &Frame) -> Frame {
        let mut f = blank(page.height);
        f.data.copy_from_slice(&page.data);
        if let Some(h) = &self.header {
            paste(&mut f, h, 0);
        }
        if let Some(b) = &self.footer {
            paste(&mut f, b, page.height - b.height);
        }
        f
    }

    /// Scrolls by `actual(i)` while telling the stitcher `hint`, until the end of the page.
    fn run(&self, page: &Frame, hint: usize, actual: impl Fn(usize) -> usize) -> Stitcher {
        let mut s = Stitcher::new(BAR, 40_000);
        assert_eq!(s.push(self.view(page, 0), 0), Step::Started);
        let last = page.height - VIEW;
        let (mut y, mut i) = (0, 0);
        while y < last {
            let next = (y + actual(i)).min(last);
            let step = s.push(self.view(page, next), hint);
            assert_eq!(
                step,
                Step::Appended(next - y),
                "scrolling from {y} to {next}"
            );
            (y, i) = (next, i + 1);
        }
        assert_eq!(s.push(self.view(page, last), hint), Step::Unchanged);
        s
    }
}

fn assert_same(actual: Frame, expected: &Frame, tolerance: u8) {
    assert_eq!(actual.height, expected.height, "height");
    for y in 0..actual.height {
        let end = (W - BAR) * 4;
        let (a, b) = (&actual.row(y)[..end], &expected.row(y)[..end]);
        assert!(
            a.iter().zip(b).all(|(p, q)| p.abs_diff(*q) <= tolerance),
            "row {y} differs"
        );
    }
}

fn check(scene: &Scene, page: &Frame, hint: usize, actual: impl Fn(usize) -> usize) {
    let s = scene.run(page, hint, actual);
    assert_eq!(s.notes(), Notes::default());
    assert_same(
        s.finish().unwrap(),
        &scene.expected(page),
        scene.noise as u8,
    );
}

#[test]
fn crop_keeps_the_right_pixels() {
    let mut frame = blank(10);
    fill(&mut frame, 3, 2, 2, 1, [1, 2, 3]);
    let part = frame.crop(3, 2, 4, 5);
    assert_eq!((part.width, part.height, part.data.len()), (4, 5, 80));
    assert_eq!(
        part.row(0)[..12],
        [1, 2, 3, 255, 1, 2, 3, 255, 255, 255, 255, 255]
    );
    assert!(part.data[16..].iter().all(|&v| v == 255));
}

#[test]
fn normal_scroll() {
    for seed in 1..20 {
        check(&Scene::default(), &page(2800, seed), 280, |_| 280);
    }
}

#[test]
fn sticky_header() {
    let scene = Scene {
        header: Some(bar(48, 5, [230, 200, 180])),
        ..Default::default()
    };
    for seed in 1..20 {
        check(&scene, &page(2500, seed), 250, |_| 250);
    }
}

#[test]
fn sticky_footer() {
    let scene = Scene {
        footer: Some(bar(40, 6, [60, 60, 60])),
        ..Default::default()
    };
    for seed in 1..20 {
        check(&scene, &page(2500, seed), 250, |_| 250);
    }
}

#[test]
fn sticky_header_and_footer() {
    let scene = Scene {
        header: Some(bar(48, 5, [255, 255, 255])),
        footer: Some(bar(40, 6, [255, 255, 255])),
        ..Default::default()
    };
    for seed in 1..20 {
        check(&scene, &page(2500, seed), 210, |_| 210);
    }
}

#[test]
fn plain_bars_do_not_hide_a_short_last_scroll() {
    let plain = |height, shade| {
        let mut f = blank(height);
        fill(&mut f, 0, 0, W, height, [shade; 3]);
        f
    };
    let scene = Scene {
        header: Some(plain(60, 90)),
        footer: Some(plain(50, 60)),
        ..Default::default()
    };
    for seed in 1..20 {
        check(&scene, &page(VIEW + 3 * 190 + 30, seed), 190, |_| 190);
    }
}

#[test]
fn header_that_becomes_sticky_after_the_first_frame() {
    let page = page(2000, 3);
    let plain = Scene::default();
    let sticky = Scene {
        header: Some(bar(40, 5, [230, 200, 180])),
        ..Default::default()
    };
    let mut s = Stitcher::new(BAR, 40_000);
    s.push(plain.view(&page, 0), 0);
    let mut y = 0;
    while y < 1600 {
        let next = (y + 250).min(1600);
        assert_eq!(
            s.push(sticky.view(&page, next), 250),
            Step::Appended(next - y)
        );
        y = next;
    }
    assert_same(s.finish().unwrap(), &page, 0);
}

#[test]
fn uneven_scroll_distance() {
    for seed in 1..20 {
        let distances = [280, 263, 291, 240, 301, 199];
        check(&Scene::default(), &page(3000, seed), 280, |i| {
            distances[i % distances.len()]
        });
    }
}

#[test]
fn small_pixel_differences() {
    let scene = Scene {
        header: Some(bar(48, 5, [230, 200, 180])),
        noise: 3,
        ..Default::default()
    };
    for seed in 1..10 {
        check(&scene, &page(2000, seed), 240, |i| 240 - i % 3);
    }
}

#[test]
fn blank_areas_with_some_detail_in_view() {
    // Gaps smaller than the overlap: the content alone decides, whatever the hint says.
    let mut p = page(2400, 9);
    fill(&mut p, 0, 500, W, 80, [255; 3]);
    fill(&mut p, 0, 1300, W, 70, [255; 3]);
    check(&Scene::default(), &p, 250, |i| 250 - (i % 4) * 9);
}

#[test]
fn blank_overlap_uses_a_trusted_hint_and_says_so() {
    let mut p = page(2400, 9);
    fill(&mut p, 0, 1000, W, 300, [255; 3]);
    let s = Scene::default().run(&p, 250, |_| 250);
    assert!(s.notes().estimated);
    assert_same(s.finish().unwrap(), &p, 0);
}

#[test]
fn blank_overlap_without_a_trusted_hint_is_refused() {
    let mut p = page(1200, 9);
    fill(&mut p, 0, 200, W, 400, [255; 3]);
    let mut s = Stitcher::new(BAR, 40_000);
    s.push(Scene::default().view(&p, 0), 0);
    assert_eq!(s.push(Scene::default().view(&p, 300), 280), Step::NoMatch);
    assert_eq!(s.height(), VIEW);
}

#[test]
fn flat_box_confirms_the_expected_distance_only() {
    let mut p = page(1200, 9);
    fill(&mut p, 0, 200, W, 500, [255; 3]);
    fill(&mut p, 40, 320, 300, 50, [90, 120, 200]);
    let scene = Scene::default();
    let mut s = Stitcher::new(BAR, 40_000);
    s.push(scene.view(&p, 0), 0);
    assert_eq!(s.push(scene.view(&p, 250), 280), Step::NoMatch);
    assert_eq!(s.push(scene.view(&p, 279), 280), Step::Appended(279));
    assert_eq!(s.notes(), Notes::default());
}

/// Identical table rows, 20 pixels each, over `range`.
fn table(p: &mut Frame, range: std::ops::Range<usize>) {
    for y in range.step_by(20) {
        fill(p, 0, y, W, 20, [255; 3]);
        fill(p, 20, y, 400, 1, [180; 3]);
        text_line(p, &mut Rng(77), 30, 400, y + 5);
    }
}

#[test]
fn repeating_rows_next_to_unique_content() {
    // The table is shorter than the overlap, so something unique is always in view.
    let mut p = page(2400, 4);
    table(&mut p, 600..700);
    table(&mut p, 1300..1380);
    check(&Scene::default(), &p, 250, |i| 250 - (i % 3) * 20);
}

#[test]
fn repeating_rows_everywhere_use_a_trusted_hint_or_nothing() {
    let mut p = page(3000, 4);
    table(&mut p, 1000..2000);
    let s = Scene::default().run(&p, 250, |_| 250);
    assert!(s.notes().estimated);
    assert_same(s.finish().unwrap(), &p, 0);

    // Off by half a row: several offsets fit equally well, none of them near the hint.
    let mut s = Stitcher::new(BAR, 40_000);
    let scene = Scene::default();
    s.push(scene.view(&p, 750), 0);
    s.push(scene.view(&p, 1000), 250);
    let before = s.height();
    assert_eq!(s.push(scene.view(&p, 1240), 250), Step::NoMatch);
    assert_eq!(s.height(), before);
}

#[test]
fn short_last_scroll() {
    for short in [1, 7, 60, 150] {
        check(&Scene::default(), &page(VIEW + 560 + short, 8), 280, |_| {
            280
        });
        let scene = Scene {
            header: Some(bar(48, 5, [230, 200, 180])),
            footer: Some(bar(40, 6, [60, 60, 60])),
            ..Default::default()
        };
        check(&scene, &page(VIEW + 420 + short, 8), 210, |_| 210);
    }
}

#[test]
fn identical_frames() {
    let p = page(1000, 2);
    let scene = Scene::default();
    let mut s = Stitcher::new(BAR, 40_000);
    s.push(scene.view(&p, 100), 0);
    assert_eq!(s.push(scene.view(&p, 100), 280), Step::Unchanged);
    // A blinking text cursor is not new content.
    let mut cursor = scene.view(&p, 100);
    fill(&mut cursor, 200, 180, 2, 14, [0; 3]);
    assert_eq!(s.push(cursor, 280), Step::Unchanged);
    assert_eq!(s.height(), VIEW);
}

#[test]
fn no_valid_match() {
    let scene = Scene::default();
    for seed in 1..40 {
        let (a, b) = (page(1000, seed), page(1000, seed + 100));
        let mut s = Stitcher::new(BAR, 40_000);
        s.push(scene.view(&a, 0), 0);
        assert_eq!(
            s.push(scene.view(&b, 300), 280),
            Step::NoMatch,
            "seed {seed}"
        );
        // Scrolled further than one viewport: nothing overlaps.
        assert_eq!(
            s.push(scene.view(&a, 450), 280),
            Step::NoMatch,
            "seed {seed}"
        );
        // The good part is untouched and capturing can continue from it.
        assert_eq!(
            s.push(scene.view(&a, 200), 280),
            Step::Appended(200),
            "seed {seed}"
        );
    }
}

/// Random pages with gaps, tables, bars and unpredictable distances. Refusing a join is fine,
/// joining at the wrong place without saying so is not.
#[test]
fn never_joins_at_the_wrong_place_silently() {
    let mut rng = Rng(424_242);
    let (mut joined, mut refused) = (0, 0);
    for seed in 1..=400 {
        let mut p = page(1400, seed);
        if rng.next(3) == 0 {
            let (y, h) = (rng.next(900), 50 + rng.next(400));
            fill(&mut p, 0, y, W, h, [255; 3]);
        }
        if rng.next(3) == 0 {
            let (y, h) = (rng.next(900), 60 + rng.next(400));
            table(&mut p, y..y + h);
        }
        let scene = Scene {
            header: (rng.next(2) == 0).then(|| bar(48, 5, [230, 200, 180])),
            footer: (rng.next(2) == 0).then(|| bar(40, 6, [255; 3])),
            noise: rng.next(3),
        };
        let start = rng.next(500);
        let distance = 1 + rng.next(450);
        let mut s = Stitcher::new(BAR, 40_000);
        s.push(scene.view(&p, start), 0);
        match s.push(scene.view(&p, start + distance), 250) {
            Step::Appended(d) => {
                assert!(
                    d == distance || s.notes().estimated,
                    "seed {seed}: {d} != {distance}"
                );
                joined += 1;
            }
            _ => refused += 1,
        }
    }
    assert!(joined > refused, "joined {joined}, refused {refused}");
}

#[test]
fn different_frame_size_is_refused() {
    let mut s = Stitcher::new(BAR, 40_000);
    s.push(blank(VIEW), 0);
    assert_eq!(s.push(blank(VIEW + 1), 280), Step::NoMatch);
}

#[test]
fn fixed_sidebar_is_matched_and_reported() {
    let p = page(2000, 11);
    let mut sidebar = blank(VIEW);
    let mut rng = Rng(5);
    for y in (10..VIEW).step_by(18) {
        text_line(&mut sidebar, &mut rng, 5, 95, y);
    }
    let view = |y: usize| {
        let mut f = Scene::default().view(&p, y);
        for row in 0..VIEW {
            let i = row * W * 4;
            f.data[i..i + 400].copy_from_slice(&sidebar.data[i..i + 400]);
        }
        f
    };
    let mut s = Stitcher::new(BAR, 40_000);
    s.push(view(0), 0);
    for (from, to) in [(0, 280), (280, 560), (560, 700)] {
        assert_eq!(s.push(view(to), 280), Step::Appended(to - from));
    }
    assert!(s.notes().fixed_side);
    let out = s.finish().unwrap();
    assert_eq!(out.height, 700 + VIEW);
    for y in 0..out.height {
        let range = 400..(W - BAR) * 4;
        assert_eq!(out.row(y)[range.clone()], p.row(y)[range], "row {y}");
    }
}

#[test]
fn stops_at_the_height_limit() {
    let p = page(3000, 2);
    let scene = Scene::default();
    let mut s = Stitcher::new(BAR, 1000);
    s.push(scene.view(&p, 0), 0);
    assert_eq!(s.push(scene.view(&p, 280), 280), Step::Appended(280));
    assert_eq!(s.push(scene.view(&p, 560), 280), Step::Appended(280));
    assert_eq!(s.push(scene.view(&p, 840), 280), Step::Full);
    let out = s.finish().unwrap();
    assert_eq!(out.height, 1000);
    assert_eq!(out.data.len(), 1000 * W * 4);
}

#[test]
fn settle_check_ignores_noise_but_not_movement() {
    let p = page(1000, 2);
    let noisy = Scene {
        noise: 3,
        ..Default::default()
    };
    let a = Scene::default().view(&p, 100);
    assert_eq!(changed_share(&a, &noisy.view(&p, 100), BAR), 0.0);
    assert!(changed_share(&a, &Scene::default().view(&p, 103), BAR) > 0.02);
}

/// Two views of a page, with `list` columns at the left that stay in place.
fn beside_a_list(list: usize) -> [Frame; 2] {
    let (p, side) = (page(1200, 8), page(VIEW, 9));
    [0, 280].map(|top| {
        let mut view = Scene::default().view(&p, top);
        for y in 0..VIEW {
            let row = &mut view.data[y * W * 4..][..list * 4];
            row.copy_from_slice(&side.row(y)[40 * 4..][..list * 4]);
        }
        view
    })
}

#[test]
fn finds_the_columns_that_scroll() {
    let [a, b] = beside_a_list(120);
    let found = scrolling_columns(&a, &b, BAR).unwrap();
    assert_eq!(found.end, W);
    assert!((118..=135).contains(&found.start), "{found:?}");
    // Everything moves, or nothing does.
    let [a, b] = beside_a_list(0);
    assert_eq!(scrolling_columns(&a, &b, BAR), None);
    assert_eq!(scrolling_columns(&a, &a, BAR), None);
}

#[test]
fn text_with_wide_margins_keeps_them() {
    let mut p = blank(1200);
    let mut rng = Rng(77);
    for line in 0..60 {
        // Some lines are much longer than most.
        let end = if line % 13 == 0 { 400 } else { 260 };
        text_line(&mut p, &mut rng, 160, end, line * 20);
    }
    let mut views = [0, 280].map(|top| Scene::default().view(&p, top));
    assert_eq!(scrolling_columns(&views[0], &views[1], BAR), None);
    // A line below a toolbar is not a list.
    for view in &mut views {
        fill(view, 0, 0, W, 1, [200; 3]);
    }
    assert_eq!(scrolling_columns(&views[0], &views[1], BAR), None);
}

#[test]
fn a_box_that_scrolls_is_not_the_page() {
    let (p, inner) = (page(1200, 3), page(1200, 4));
    let with_box = |scrolled: usize| {
        let mut view = Scene::default().view(&p, 0);
        let part = Scene::default().view(&inner, scrolled);
        for y in 150..290 {
            view.data[(y * W + 90) * 4..][..300 * 4]
                .copy_from_slice(&part.row(y)[90 * 4..][..300 * 4]);
        }
        view
    };
    let found = change(&with_box(0), &with_box(60)).unwrap();
    assert!(found.boxed);
    assert!(found.columns.start >= 90 && found.columns.end <= 390);
    // The page itself, also with bars above and below it.
    let bars = Scene {
        header: Some(page(50, 20)),
        footer: Some(page(40, 21)),
        ..Default::default()
    };
    for scene in [Scene::default(), bars] {
        let found = change(&scene.view(&p, 0), &scene.view(&p, 280)).unwrap();
        assert!(!found.boxed && found.columns.len() > W * 3 / 4);
    }
    assert!(change(&with_box(0), &with_box(0)).is_none());
}

/// A view where nothing is as it should be.
fn chaos(seed: u64) -> Frame {
    let mut frame = blank(VIEW);
    let mut rng = Rng(seed);
    for pixels in frame.data.as_chunks_mut::<32>().0 {
        let value = rng.next(256) as u8;
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[..3].fill(value);
        }
    }
    frame
}

#[test]
fn joins_by_distance_only_until_something_matches() {
    let p = page(3000, 5);
    let scene = Scene::default();
    let at = |top: usize| scene.view(&p, top);
    let mut s = Stitcher::new(BAR, 40_000);
    s.push(at(0), 0);
    // It is not known yet whether scrolling goes as far as it should.
    assert_eq!(s.push_unmatched(chaos(1), 280), Step::NoMatch);
    assert_eq!(s.push(at(280), 280), Step::Appended(280));
    let good = s.pixels().to_vec();
    for seed in [2, 3] {
        assert_eq!(s.push(chaos(seed), 280), Step::NoMatch);
        assert_eq!(s.push_unmatched(chaos(seed), 280), Step::Appended(280));
    }
    assert!(s.is_unproven() && !s.notes().unmatched);
    assert_eq!(s.height(), 840 + VIEW);
    // Nothing came after it that shows that the page went on.
    assert!(s.drop_unproven() && !s.is_unproven());
    assert_eq!(s.pixels(), good);

    let mut s = Stitcher::new(BAR, 40_000);
    s.push(at(0), 0);
    s.push(at(280), 280);
    // Half of the next view does not match, and then the page is as before.
    let mut half = at(560);
    let other = chaos(4);
    half.data[..VIEW / 2 * W * 4].copy_from_slice(&other.data[..VIEW / 2 * W * 4]);
    assert!(matches!(s.push_unmatched(half, 280), Step::Appended(280)));
    assert_eq!(s.push(at(640), 80), Step::Appended(80));
    assert!(!s.is_unproven() && s.notes().unmatched);
    assert_eq!(s.finish().unwrap().height, 640 + VIEW);
}

#[test]
fn an_animation_alone_does_not_make_the_page_longer() {
    let p = page(1200, 6);
    let still = |seed: u64| {
        let mut view = Scene::default().view(&p, 280);
        let noise = chaos(seed);
        for y in 200..270 {
            view.data[(y * W + 60) * 4..][..150 * 4]
                .copy_from_slice(&noise.row(y)[60 * 4..][..150 * 4]);
        }
        view
    };
    let mut s = Stitcher::new(BAR, 40_000);
    s.push(Scene::default().view(&p, 0), 0);
    assert_eq!(s.push(still(1), 280), Step::Appended(280));
    let height = s.height();
    assert_eq!(s.push_unmatched(still(2), 280), Step::Unchanged);
    assert_eq!(s.height(), height);
}

#[test]
fn rounded_corners_are_filled_with_the_page() {
    let mut frame = blank(VIEW);
    fill(&mut frame, 0, 0, W, VIEW, [200, 180, 160]);
    let whole = frame.data.clone();
    for (y, cut) in [(VIEW - 1, 12), (VIEW - 2, 7), (VIEW - 5, 1)] {
        for x in (0..cut).chain(W - cut..W) {
            frame.data[(y * W + x) * 4..][..4].fill(0);
        }
    }
    fill_corners(&mut frame);
    assert_eq!(frame.data, whole);
    // Something else that is see-through stays so.
    let mut glass = blank(VIEW);
    glass.data[..].fill(0);
    let before = glass.data.clone();
    fill_corners(&mut glass);
    assert_eq!(glass.data, before);
}

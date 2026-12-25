//! Runs the capture loop on pages in memory that behave like real ones, well and badly.

use std::cell::Cell;

use super::*;

const W: usize = 400;
const VIEW: usize = 300;

/// Fast enough for tests, with the same proportions as the real one.
const PACE: Pace = Pace {
    poll: Duration::ZERO,
    react: Duration::from_millis(12),
    quiet: Duration::ZERO,
    restless: Duration::from_millis(25),
    give_up: Duration::from_millis(60),
};

/// Rows of random blocks, so that every part of the page is different.
fn page(height: usize) -> Vec<u8> {
    let mut data = vec![255u8; W * height * 4];
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut random = |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 16) as usize % below
    };
    for line in 0..height / 16 {
        let mut x = 20;
        while x < W - 60 {
            for part in 0..5 {
                if random(3) > 0 {
                    fill(&mut data, x + random(3), line * 16 + 3 + part * 2, 5, 2, 40);
                }
            }
            x += 9;
        }
    }
    data
}

fn fill(data: &mut [u8], x: usize, y: usize, width: usize, height: usize, value: u8) {
    for row in y..y + height {
        let start = (row * W + x) * 4;
        if let Some(pixels) = data.get_mut(start..start + width * 4) {
            pixels
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .for_each(|p| p[..3].fill(value));
        }
    }
}

struct FakeView {
    page: Vec<u8>,
    top: usize,
    /// Where a smooth scroll is going, and how far it gets between two pictures.
    target: usize,
    speed: usize,
    /// Share of a requested scroll that happens.
    accuracy: f64,
    /// Places where scrolling does nothing.
    dead_aims: usize,
    header: usize,
    footer: usize,
    /// Rows that appear once the end is reached, a few pictures later.
    more: Vec<u8>,
    wait_for_more: usize,
    /// Rows of the view that are different in every picture.
    animated: usize,
    pictures: usize,
    scrolls: usize,
    /// After so many scrolls, the window is gone.
    closes_after: usize,
    fails_after: usize,
    stops_after: usize,
    pauses: Cell<usize>,
    /// Rows by which the end of the page bounces, and for how many pictures it still does.
    bounce: usize,
    bouncing: usize,
    /// Shows a scrollbar over the page while it scrolls.
    scrollbar: bool,
}

impl FakeView {
    fn new(page: Vec<u8>) -> Self {
        Self {
            page,
            top: 0,
            target: 0,
            speed: usize::MAX,
            accuracy: 1.0,
            dead_aims: 0,
            header: 0,
            footer: 0,
            more: Vec::new(),
            wait_for_more: 3,
            animated: 0,
            pictures: 0,
            scrolls: 0,
            closes_after: usize::MAX,
            fails_after: usize::MAX,
            stops_after: usize::MAX,
            pauses: Cell::new(0),
            bounce: 0,
            bouncing: 0,
            scrollbar: false,
        }
    }

    fn last_top(&self) -> usize {
        self.page.len() / (W * 4) - VIEW
    }

    fn run(&mut self) -> (Frame, String) {
        let stop = AtomicBool::new(false);
        let mut view = Stoppable {
            view: self,
            stop: &stop,
        };
        let shot = match join_page(&mut view, 1.0, PACE, &stop, &|_| {}) {
            Ok(Some(shot)) => shot,
            Ok(None) => panic!("nothing captured"),
            Err(CaptureError::Failed(message)) => panic!("{message}"),
            Err(CaptureError::NotPermitted) => panic!("not permitted"),
        };
        let frame = Arc::try_unwrap(shot.frame).ok().unwrap();
        let note = shot.note.or(shot.remark.map(String::from));
        (frame, note.unwrap_or_default())
    }
}

/// Presses Stop after a number of scrolls.
struct Stoppable<'a> {
    view: &'a mut FakeView,
    stop: &'a AtomicBool,
}

impl View for Stoppable<'_> {
    fn take(&mut self) -> Result<Frame, CaptureError> {
        let v = &mut *self.view;
        v.pictures += 1;
        if v.scrolls >= v.fails_after {
            return Err("no picture".into());
        }
        v.top = if v.target > v.top {
            v.target.min(v.top.saturating_add(v.speed))
        } else {
            v.target.max(v.top.saturating_sub(v.speed))
        };
        if v.top == v.last_top() && !v.more.is_empty() {
            v.wait_for_more = v.wait_for_more.saturating_sub(1);
            if v.wait_for_more == 0 {
                let more = std::mem::take(&mut v.more);
                v.page.extend(more);
            }
        }
        let start = v.top * W * 4;
        let mut data = v.page[start..start + VIEW * W * 4].to_vec();
        if v.bouncing > 0 {
            v.bouncing -= 1;
            data.drain(..v.bounce * W * 4);
            data.resize(VIEW * W * 4, 240);
        }
        fill(&mut data, 0, 0, W, v.header, 90);
        fill(&mut data, 0, VIEW - v.footer, W, v.footer, 60);
        if v.animated > 0 {
            let value = (v.pictures * 67 % 200) as u8;
            fill(&mut data, 100, VIEW / 2, 120, v.animated, value);
        }
        if v.scrollbar && v.scrolls > 0 {
            let length = VIEW * VIEW * W * 4 / v.page.len();
            let y = v.top * (VIEW - length) / v.last_top().max(1);
            fill(&mut data, W - 9, y, 7, length, 125);
        }
        Ok(Frame {
            width: W,
            height: VIEW,
            data,
        })
    }

    fn scroll(&mut self, aim: usize, points: i32) {
        let v = &mut *self.view;
        v.scrolls += 1;
        if v.scrolls >= v.stops_after {
            self.stop.store(true, Ordering::Relaxed);
        }
        if aim < v.dead_aims {
            return;
        }
        let points = (points as f64 * v.accuracy) as i64;
        if v.target as i64 - points > v.last_top() as i64 && v.bounce > 0 {
            v.bouncing = 6;
        }
        v.target = (v.target as i64 - points).clamp(0, v.last_top() as i64) as usize;
    }

    fn check(&self, _: usize) -> Result<(), &'static str> {
        if self.view.scrolls >= self.view.closes_after {
            return Err("Stopped early: the window was closed or hidden.");
        }
        Ok(())
    }

    fn wants_pause(&self) -> bool {
        let left = self.view.pauses.get();
        self.view.pauses.set(left.saturating_sub(1));
        left > 0
    }
}

/// Compares with the start of `page`, without the strip for the scrollbar.
fn assert_shows(frame: &Frame, page: &[u8], rows: std::ops::Range<usize>) {
    for y in rows {
        let row = &page[y * W * 4..][..(W - SCROLLBAR as usize) * 4];
        assert_eq!(&frame.row(y)[..row.len()], row, "row {y}");
    }
}

fn assert_complete(view: &mut FakeView) {
    let page = view.page.clone();
    let height = page.len() / (W * 4);
    let (frame, note) = view.run();
    assert_eq!((frame.height, note.as_str()), (height, ""));
    assert_shows(&frame, &page, view.header..height - view.footer);
}

#[test]
fn captures_a_page_from_wherever_it_was() {
    let mut view = FakeView::new(page(1700));
    (view.top, view.target) = (900, 900);
    assert_complete(&mut view);
}

#[test]
fn waits_for_smooth_scrolling() {
    let mut view = FakeView::new(page(1500));
    view.speed = 35;
    (view.top, view.target) = (200, 200);
    assert_complete(&mut view);
}

#[test]
fn does_not_trust_the_scroll_distance() {
    for accuracy in [0.35, 0.8, 1.15] {
        let mut view = FakeView::new(page(1600));
        view.accuracy = accuracy;
        assert_complete(&mut view);
    }
}

#[test]
fn a_bounce_at_the_end_is_not_content() {
    for height in [1500, 1620, 1711] {
        let mut view = FakeView::new(page(height));
        view.bounce = 26;
        assert_complete(&mut view);
    }
}

#[test]
fn keeps_sticky_bars_once() {
    let mut view = FakeView::new(page(1600));
    (view.header, view.footer) = (40, 30);
    assert_complete(&mut view);
}

#[test]
fn tries_another_place_if_the_middle_does_not_scroll() {
    for dead in [1, 2] {
        let mut view = FakeView::new(page(1200));
        view.dead_aims = dead;
        assert_complete(&mut view);
    }
}

#[test]
fn waits_for_content_that_loads_at_the_end() {
    let all = page(1900);
    let mut view = FakeView::new(all[..W * 4 * 1100].to_vec());
    view.more = all[W * 4 * 1100..].to_vec();
    let (frame, note) = view.run();
    assert_eq!((frame.height, note.as_str()), (1900, ""));
    assert_shows(&frame, &all, 0..1900);
}

#[test]
fn waits_while_the_user_is_on_the_panel() {
    let mut view = FakeView::new(page(900));
    view.pauses = Cell::new(2);
    assert_complete(&mut view);
}

#[test]
fn a_page_that_fits_is_reported() {
    let mut view = FakeView::new(page(VIEW));
    let (frame, note) = view.run();
    assert_eq!(frame.height, VIEW);
    assert!(note.contains("did not scroll"), "{note}");
}

#[test]
fn stop_and_closing_keep_what_was_captured() {
    let all = page(3000);
    let mut view = FakeView::new(all.clone());
    view.stops_after = 5;
    let (frame, note) = view.run();
    assert!(frame.height > VIEW && frame.height < 3000 && note.contains("before the end"));
    assert_shows(&frame, &all, 0..frame.height);

    let mut view = FakeView::new(all.clone());
    view.fails_after = 5;
    let (frame, note) = view.run();
    assert!(frame.height > VIEW && frame.height < 3000 && note.contains("did not deliver"));
    assert_shows(&frame, &all, 0..frame.height);

    let mut view = FakeView::new(all.clone());
    view.closes_after = 5;
    let (frame, note) = view.run();
    assert!(frame.height > VIEW && frame.height < 3000 && note.contains("closed"));
    assert_shows(&frame, &all, 0..frame.height);
}

#[test]
fn an_animation_does_not_spoil_the_page_silently() {
    let all = page(1500);
    let mut view = FakeView::new(all.clone());
    view.animated = 20;
    let (frame, note) = view.run();
    // It may end early, but then it has to say so.
    assert!(
        frame.height == 1500 || !note.is_empty(),
        "{} {note}",
        frame.height
    );
}

#[test]
fn a_long_blank_part_does_not_end_the_page_silently() {
    for gap in [200, 500, 900] {
        let mut all = page(2600);
        fill(&mut all, 0, 700, W, gap, 255);
        let mut view = FakeView::new(all.clone());
        let (frame, note) = view.run();
        // Either all of it, or a warning and a correct start.
        if frame.height == 2600 {
            assert_shows(&frame, &all, 0..2600);
        } else {
            assert!(
                !note.is_empty(),
                "gap {gap}: {} rows without a word",
                frame.height
            );
            assert_shows(&frame, &all, 0..700);
        }
    }
}

#[test]
fn no_scrollbar_in_the_picture() {
    let mut view = FakeView::new(page(2100));
    view.scrollbar = true;
    let page = view.page.clone();
    let (frame, note) = view.run();
    assert_eq!((frame.height, note.as_str()), (2100, ""));
    assert!(frame.data == page);
}

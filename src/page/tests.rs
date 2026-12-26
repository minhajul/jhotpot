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
    only_first_aim: bool,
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
    /// Rows of the page that look different in every picture.
    restless: Range<usize>,
    /// Width of a list at the left that stays in place, or scrolls by itself at the last aim.
    list: usize,
    list_top: usize,
    list_scrolls: bool,
    /// Rows of the page with a box in the middle. It takes the scrolling at the first aim for as
    /// long as it is in the middle and has something left, or plays by itself.
    inner: Range<usize>,
    inner_left: usize,
    inner_plays: bool,
    /// The columns that are shown, if the capture may choose them.
    columns: Option<Range<usize>>,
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
            only_first_aim: false,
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
            restless: 0..0,
            list: 0,
            list_top: 0,
            list_scrolls: false,
            inner: 0..0,
            inner_left: 0,
            inner_plays: false,
            columns: None,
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
        let mut state = 0x9E37_79B9 * (v.pictures as u64 + 1);
        for y in v.restless.clone() {
            if !(v.top..v.top + VIEW).contains(&y) {
                continue;
            }
            for x in (0..W).step_by(8) {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                fill(&mut data, x, y - v.top, 8, 1, (state >> 33) as u8);
            }
        }
        let part = if v.inner_plays {
            v.pictures * 23 % VIEW
        } else {
            v.inner_left * 60
        };
        let other = page(VIEW * 4);
        for y in v
            .inner
            .clone()
            .filter(|y| (v.top..v.top + VIEW).contains(y))
        {
            let from = ((part + y - v.inner.start) * W + 120) * 4;
            data[((y - v.top) * W + 120) * 4..][..160 * 4]
                .copy_from_slice(&other[from..from + 160 * 4]);
        }
        if v.list > 0 {
            let list = page(VIEW * 4);
            for y in 0..VIEW {
                let from = ((v.list_top + y) * W + 20) * 4;
                let row = &mut data[y * W * 4..][..v.list * 4];
                row.copy_from_slice(&list[from..from + v.list * 4]);
            }
            fill(&mut data, v.list, 0, 2, VIEW, 90);
        }
        if v.scrollbar && v.scrolls > 0 {
            let length = VIEW * VIEW * W * 4 / v.page.len();
            let y = v.top * (VIEW - length) / v.last_top().max(1);
            fill(&mut data, W - 9, y, 7, length, 125);
        }
        let frame = Frame {
            width: W,
            height: VIEW,
            data,
        };
        Ok(match &v.columns {
            Some(columns) => frame.crop(columns.start, 0, columns.len(), VIEW),
            None => frame,
        })
    }

    fn scroll(&mut self, aim: usize, points: i32) {
        let v = &mut *self.view;
        v.scrolls += 1;
        if v.scrolls >= v.stops_after {
            self.stop.store(true, Ordering::Relaxed);
        }
        if aim < v.dead_aims || v.only_first_aim && aim > 0 {
            return;
        }
        if aim == 0 && v.inner_left > 0 && v.inner.contains(&(v.top + VIEW / 2)) {
            v.inner_left -= 1;
            return;
        }
        if v.list_scrolls && aim == AIMS.len() - 1 {
            let top = v.list_top as i64 - points as i64;
            v.list_top = top.clamp(0, VIEW as i64 * 3) as usize;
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

    fn leaves_out_sides(&self) -> bool {
        self.view.columns.is_some()
    }

    fn narrow(&mut self, columns: Range<usize>) {
        self.view.columns = Some(columns);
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

#[test]
fn goes_on_after_a_part_that_changes_all_the_time() {
    let all = page(3000);
    let mut view = FakeView::new(all.clone());
    view.restless = 900..1700;
    let (frame, note) = view.run();
    assert_eq!(frame.height, 3000, "{note}");
    assert!(note.contains("changed while it scrolled"), "{note}");
    assert_shows(&frame, &all, 0..900);
    assert_shows(&frame, &all, 1700..3000);
}

#[test]
fn does_not_guess_how_a_page_ends() {
    let all = page(2000);
    let mut view = FakeView::new(all.clone());
    view.restless = 900..2000;
    let (frame, note) = view.run();
    assert!(note.contains("Stopped early"), "{note}");
    assert!(!note.contains("changed"), "{note}");
    assert!((900..1300).contains(&frame.height), "{}", frame.height);
    assert_shows(&frame, &all, 0..900);
}

#[test]
fn does_not_go_on_if_the_distance_was_wrong_before() {
    let mut view = FakeView::new(page(3000));
    view.restless = 900..1700;
    view.accuracy = 0.8;
    let (frame, note) = view.run();
    assert!(
        frame.height < 1300 && note.contains("Stopped early"),
        "{note}"
    );
}

#[test]
fn a_list_beside_the_page_is_not_more_page() {
    let mut view = FakeView::new(page(1500));
    (view.list, view.list_scrolls) = (90, true);
    let (frame, note) = view.run();
    assert_eq!(frame.height, 1500, "{note}");
}

#[test]
fn leaves_out_a_list_beside_the_page() {
    let all = page(1700);
    let mut view = FakeView::new(all.clone());
    (view.list, view.columns) = (90, Some(0..W));
    let (frame, note) = view.run();
    assert_eq!((frame.height, note.as_str()), (1700, ""));
    // Nothing of the list, and all of the page.
    let start = W - frame.width;
    assert!((90..=92).contains(&start), "{start}");
    for y in 0..1700 {
        let row = &all[(y * W + start + 2) * 4..][..(W - start - 2 - SCROLLBAR as usize) * 4];
        assert_eq!(&frame.row(y)[8..][..row.len()], row, "row {y}");
    }
}

#[test]
fn a_page_without_a_list_keeps_its_width() {
    let all = page(1200);
    let mut view = FakeView::new(all.clone());
    view.columns = Some(0..W);
    let (frame, note) = view.run();
    assert_eq!(
        (frame.width, frame.height, note.as_str()),
        (W, 1200, ""),
        "{:?}",
        view.columns
    );
    assert_shows(&frame, &all, 0..1200);
}

/// A page with a header over the whole width, and then a narrow column of text.
fn narrow_page(height: usize) -> Vec<u8> {
    let mut data = page(height);
    for (x, width) in [(0, 130), (270, W - 270)] {
        fill(&mut data, x, 420, width, height - 420, 255);
    }
    data
}

#[test]
fn text_that_is_narrower_than_the_header_is_still_the_page() {
    let all = narrow_page(2600);
    let mut view = FakeView::new(all.clone());
    // The box makes it try the other places.
    (view.inner, view.inner_left) = (960..1050, 4);
    let (frame, note) = view.run();
    assert_eq!(frame.height, 2600, "{note}");
    assert_shows(&frame, &all, 0..950);
    assert_shows(&frame, &all, 1060..2600);
}

#[test]
fn says_so_if_a_box_keeps_the_page_from_scrolling() {
    let mut view = FakeView::new(page(2000));
    (view.inner, view.inner_left) = (540..630, 15);
    // Nothing happens at the other places.
    view.only_first_aim = true;
    let (frame, note) = view.run();
    assert!(frame.height < 2000);
    assert!(note.contains("Stopped early"), "{note}");
}

#[test]
fn a_video_at_the_end_does_not_matter() {
    let mut view = FakeView::new(page(1500));
    (view.inner, view.inner_plays) = (1330..1410, true);
    let (frame, note) = view.run();
    assert_eq!(frame.height, 1500, "{note}");
    assert!(!note.contains("Stopped"), "{note}");
}

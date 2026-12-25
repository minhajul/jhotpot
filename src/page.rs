//! Captures an entire page: scroll, wait, take a picture, join, repeat. Runs on a worker thread.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use objc2_core_foundation::{CFRetained, CGPoint, CGRect};
use objc2_core_graphics::{
    CGAssociateMouseAndMouseCursorPosition, CGEvent, CGEventFlags, CGEventSource,
    CGEventSourceStateID, CGEventTapLocation, CGEventType, CGMouseButton, CGRectContainsPoint,
    CGScrollEventUnit, CGWarpMouseCursorPosition,
};

use crate::capture::{Camera, CaptureError, PixelRect, Shot};
use crate::scrollbar;
use crate::stitch::{Frame, Step, Stitcher, changed_share};
use crate::target::{self, Window};
use crate::thumbnail::Thumbnail;

pub const THUMBNAIL_WIDTH: usize = 360;
const MAX_HEIGHT: usize = 40_000;
/// Share of the free height to scroll per step. The rest is the overlap used for matching.
const STEP: f64 = 0.7;
/// Width in points of the strip on the right that may show a scrollbar.
pub const SCROLLBAR: f64 = 16.0;

/// How far a capture has come.
pub struct Joined {
    pub picture: Arc<Frame>,
    /// Height of the real picture in pixels. The rest is in pixels of that as well.
    pub height: usize,
    /// Height of the visible part of the page.
    pub view: usize,
    /// Where the last two views start.
    pub tops: [usize; 2],
}

pub enum Progress {
    Scrolling,
    Captured(Joined),
    Paused,
}

fn pointer_position() -> CGPoint {
    CGEvent::location(CGEvent::new(None).as_deref())
}

/// Sends scroll events to a point. Scroll events go to whatever is under the pointer, so the
/// pointer is moved there briefly and then taken out of the page, where it cannot cause hover
/// effects. Dropping this puts it back where the user left it.
struct Scroller {
    source: Option<CFRetained<CGEventSource>>,
    area: CGRect,
    /// Where the pointer waits if the user left it inside the page.
    parking: CGPoint,
    original: CGPoint,
    last_set: CGPoint,
}

impl Scroller {
    fn new(area: CGRect, window: CGRect) -> Self {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        // By default the real mouse is ignored for a quarter of a second after each event.
        CGEventSource::set_local_events_suppression_interval(source.as_deref(), 0.0);
        let original = pointer_position();
        // Just above the page is usually a toolbar. A page that fills the window has none; then
        // use its left edge.
        let above = CGPoint::new(area.mid().x, area.min().y - 3.0);
        let parking = if CGRectContainsPoint(window, above) {
            above
        } else {
            CGPoint::new(area.min().x + 1.0, area.mid().y)
        };
        Self {
            source,
            area,
            parking,
            original,
            last_set: original,
        }
    }

    fn warp(&mut self, to: CGPoint) {
        CGWarpMouseCursorPosition(to);
        CGAssociateMouseAndMouseCursorPosition(true);
        self.last_set = to;
    }

    /// Moves the pointer so that apps notice, unlike `warp`.
    fn move_to(&mut self, to: CGPoint) {
        self.warp(to);
        let event = CGEvent::new_mouse_event(
            self.source.as_deref(),
            CGEventType::MouseMoved,
            to,
            CGMouseButton::Left,
        );
        CGEvent::post(CGEventTapLocation::SessionEventTap, event.as_deref());
    }

    fn user_moved_pointer(&self) -> bool {
        let here = pointer_position();
        (here.x - self.last_set.x).abs() > 2.0 || (here.y - self.last_set.y).abs() > 2.0
    }

    /// Scrolls by `points`; positive is towards the top. Sent as several events of at most
    /// `chunk` points, like a trackpad would.
    fn scroll(&mut self, aim: CGPoint, points: i32, chunk: i32) {
        if self.user_moved_pointer() {
            self.original = pointer_position();
        }
        self.warp(aim);
        let mut left = points;
        while left != 0 {
            let part = left.clamp(-chunk, chunk);
            let event = CGEvent::new_scroll_wheel_event2(
                self.source.as_deref(),
                CGScrollEventUnit::Pixel,
                1,
                part,
                0,
                0,
            );
            CGEvent::set_location(event.as_deref(), aim);
            // The keys of the shortcut may still be down, and Cmd or Shift change what scrolling
            // does.
            CGEvent::set_flags(event.as_deref(), CGEventFlags::empty());
            CGEvent::post(CGEventTapLocation::SessionEventTap, event.as_deref());
            left -= part;
            sleep(Duration::from_millis(3));
        }
        // Give the window server time to route the events before the pointer leaves.
        sleep(Duration::from_millis(30));
        let rest = if CGRectContainsPoint(self.area, self.original) {
            self.parking
        } else {
            self.original
        };
        self.move_to(rest);
    }
}

impl Drop for Scroller {
    fn drop(&mut self) {
        if !self.user_moved_pointer() {
            self.move_to(self.original);
        }
    }
}

/// The page as the capture sees it. Separate from the loop, so that the loop can be tested with
/// pages that only exist in memory.
trait View {
    fn take(&mut self) -> Result<Frame, CaptureError>;
    /// Scrolls by `points`; positive is towards the top. `aim` is one of [`AIMS`] places to do so.
    fn scroll(&mut self, aim: usize, points: i32);
    /// Whether it is still safe to scroll, or what the user did to the page.
    fn check(&self, aim: usize) -> Result<(), &'static str>;
    /// Whether the user is about to press Stop and must not lose the pointer.
    fn wants_pause(&self) -> bool;
}

/// Usually the middle works. If it is over something that does not scroll the page, such as a map
/// or an inner list, the others are closer to the sides.
const AIMS: [f64; 3] = [0.5, 0.9, 0.1];

/// How long to wait for a page.
#[derive(Clone, Copy)]
struct Pace {
    /// Between two pictures.
    poll: Duration,
    /// For the first reaction to a scroll.
    react: Duration,
    /// How long nothing may change before the page counts as settled.
    quiet: Duration,
    /// After this, go on although a small part of the page still changes.
    restless: Duration,
    /// Go on after this, settled or not.
    give_up: Duration,
}

/// Share of the pixels that may be different in two pictures of the same view.
const SAME: f64 = 0.0002;
/// Share that an animation in a page may change. More than that may be the page still loading.
const RESTLESS: f64 = 0.1;

impl Pace {
    const fn new(react: u64, quiet: u64, restless: u64, give_up: u64) -> Self {
        Self {
            poll: Duration::from_millis(30),
            react: Duration::from_millis(react),
            quiet: Duration::from_millis(quiet),
            restless: Duration::from_millis(restless),
            give_up: Duration::from_millis(give_up),
        }
    }
}

/// What was joined before is still good.
const NO_PICTURE: &str = "Stopped early: macOS did not deliver the next picture.";

const NORMAL: Pace = Pace::new(300, 0, 500, 1500);
const SLOW: Pace = Pace::new(1500, 700, 3000, 6000);

/// A page in a window on screen.
struct LiveView<'a> {
    window: &'a Window,
    camera: Camera,
    crop: PixelRect,
    scroller: Scroller,
    area: CGRect,
    panel: CGRect,
}

impl LiveView<'_> {
    fn aim(&self, aim: usize) -> CGPoint {
        CGPoint::new(
            self.area.min().x + self.area.size.width * AIMS[aim],
            self.area.mid().y,
        )
    }
}

impl View for LiveView<'_> {
    fn take(&mut self) -> Result<Frame, CaptureError> {
        self.camera.take(Some(self.crop))
    }

    fn scroll(&mut self, aim: usize, points: i32) {
        // Small events like those of a trackpad, except to get to the top.
        let chunk = if points > 5_000 { 10_000 } else { 100 };
        self.scroller.scroll(self.aim(aim), points, chunk);
    }

    fn check(&self, aim: usize) -> Result<(), &'static str> {
        check_target(self.window, self.aim(aim))
    }

    fn wants_pause(&self) -> bool {
        self.scroller.user_moved_pointer() && CGRectContainsPoint(self.panel, pointer_position())
    }
}

/// Part of the window's picture that shows `area`.
pub fn crop_for(camera: &Camera, window: &Window, area: CGRect) -> Result<PixelRect, CaptureError> {
    let px = |v: f64, max: usize| ((v * camera.scale).round() as usize).min(max);
    let (min, max, origin) = (area.min(), area.max(), window.bounds.origin);
    let (x, y) = (
        px(min.x - origin.x, camera.width),
        px(min.y - origin.y, camera.height),
    );
    let crop = PixelRect {
        x,
        y,
        width: px(max.x - origin.x, camera.width) - x,
        height: px(max.y - origin.y, camera.height) - y,
    };
    if crop.width < 48 || crop.height < 48 {
        return Err("The scrollable area is too small.".into());
    }
    Ok(crop)
}

/// Captures the scrollable `area` of `window`, which must be inside it, from top to bottom until
/// `stop` is set. Returns `None` if stopped before anything was captured.
///
/// Scrolling pauses while the user has the pointer on the progress `panel`: the pointer is borrowed
/// for a moment on every scroll, and a click on Stop would miss.
pub fn capture(
    window: &Window,
    area: CGRect,
    panel: CGRect,
    stop: &AtomicBool,
    slow: bool,
    progress: &dyn Fn(Progress),
) -> Result<Option<Shot>, CaptureError> {
    progress(Progress::Scrolling);
    let camera = Camera::window(window.id)?.without_child_windows();
    let scale = camera.scale;
    let crop = crop_for(&camera, window, area)?;
    let mut view = LiveView {
        window,
        camera,
        crop,
        scroller: Scroller::new(area, window.bounds),
        area,
        panel,
    };
    let pace = if slow { SLOW } else { NORMAL };
    join_page(&mut view, scale, pace, stop, progress)
}

/// Captures until two pictures in a row are the same, or until only a small part still changes,
/// because some animations never end. If `before` is given, it first waits a moment for the view to
/// become different from it.
fn settled(
    view: &mut dyn View,
    before: Option<&Frame>,
    scrollbar: usize,
    pace: Pace,
    stop: &AtomicBool,
) -> Result<Rc<Frame>, CaptureError> {
    let start = Instant::now();
    let mut last_change = start;
    let mut last: Option<Frame> = None;
    loop {
        sleep(pace.poll);
        let mut now = view.take()?;
        let change = |other: &Frame| changed_share(other, &now, scrollbar);
        let time = start.elapsed();
        let reacted = time > pace.react || before.is_none_or(|b| change(b) > SAME);
        let changed = last.as_ref().map_or(1.0, change);
        if changed > SAME {
            last_change = Instant::now();
        }
        let steady = changed <= SAME && last_change.elapsed() >= pace.quiet;
        let restless = changed <= RESTLESS && time > pace.restless;
        if reacted && (steady || restless) || time > pace.give_up || stop.load(Ordering::Relaxed) {
            scrollbar::hide(&mut now, scrollbar);
            return Ok(Rc::new(now));
        }
        last = Some(now);
    }
}

/// Scrolls through a page from top to bottom and joins what it sees.
fn join_page(
    page: &mut dyn View,
    scale: f64,
    pace: Pace,
    stop: &AtomicBool,
    progress: &dyn Fn(Progress),
) -> Result<Option<Shot>, CaptureError> {
    let scrollbar = (SCROLLBAR * scale) as usize;
    let stopped = || stop.load(Ordering::Relaxed);
    let mut aim = 0;
    let mut view = settled(page, None, scrollbar, pace, stop)?;
    // One big scroll is enough for most apps, but some limit the distance per event. Do not go on
    // for long: chats load older content forever, and animated pages never look the same.
    for _ in 0..4 {
        if stopped() {
            return Ok(None);
        }
        page.check(aim)?;
        page.scroll(aim, 50_000);
        let next = settled(page, Some(&view), scrollbar, pace, stop)?;
        let at_top = changed_share(&view, &next, scrollbar) <= RESTLESS;
        view = next;
        if at_top {
            break;
        }
    }
    if stopped() {
        return Ok(None);
    }

    let mut stitcher = Stitcher::new(scrollbar, MAX_HEIGHT);
    let mut done = stitcher.push(Rc::clone(&view), 0) == Step::Full;
    let mut problem = None;
    let mut moved = false;
    let mut unchanged = 0;
    let mut bounces = 0;
    let view_height = view.height;
    let mut thumbnail = Thumbnail::new(view.width, THUMBNAIL_WIDTH);
    let mut top = 0;
    let mut report = |stitcher: &Stitcher| {
        thumbnail.update(stitcher.pixels(), stitcher.changed_from());
        let height = stitcher.height();
        let last = std::mem::replace(&mut top, height.saturating_sub(view_height));
        let picture = Arc::new(thumbnail.frame());
        progress(Progress::Captured(Joined {
            picture: picture.clone(),
            height,
            view: view_height,
            tops: [last, top],
        }));
        picture
    };
    let mut map = report(&stitcher);

    while !done && !stopped() {
        while page.wants_pause() && !stopped() {
            progress(Progress::Paused);
            sleep(Duration::from_millis(100));
        }
        if stopped() {
            break;
        }
        if let Err(message) = page.check(aim) {
            problem = Some(message);
            break;
        }
        let height = stitcher.height();
        let distance = (stitcher.free_height() as f64 / scale * STEP)
            .round()
            .max(20.0) as i32;
        let expected = (distance as f64 * scale) as usize;
        page.scroll(aim, -distance);
        let Ok(next) = settled(page, Some(&view), scrollbar, pace, stop) else {
            problem = Some(NO_PICTURE);
            break;
        };
        view = next;
        if stopped() {
            break;
        }
        let mut step = stitcher.push(Rc::clone(&view), expected);
        // Go back up a bit for a larger overlap, which also gives late content time to load.
        let mut left = distance;
        for back in [distance * 2 / 5, distance * 7 / 20] {
            if step != Step::NoMatch || stopped() {
                break;
            }
            left -= back;
            page.scroll(aim, back);
            let Ok(next) = settled(page, Some(&view), scrollbar, pace, stop) else {
                break;
            };
            view = next;
            step = stitcher.push(Rc::clone(&view), (left as f64 * scale) as usize);
        }
        if stopped() {
            break;
        }
        // Much less than asked for: the end of the page, which may bounce. Look again when it had
        // time to come back, so that the bounce does not end up in the picture.
        if matches!(step, Step::Appended(rows) if rows * 3 < expected) {
            sleep(pace.react);
            let Ok(next) = settled(page, None, scrollbar, pace, stop) else {
                problem = Some(NO_PICTURE);
                break;
            };
            view = next;
            stitcher.push(Rc::clone(&view), 1);
            if stitcher.height() <= height + 2 {
                step = Step::Unchanged;
            }
        }
        match step {
            Step::Started | Step::Appended(_) => {
                moved = true;
                unchanged = 0;
            }
            Step::Unchanged => {
                // The end, unless the scrolling went to something else under the pointer, such as a
                // list inside the page. So try the other places as well. This also gives content
                // time that only loads at the bottom.
                unchanged += 1;
                aim = (aim + 1) % AIMS.len();
                // A blank view looks the same while it moves.
                done = unchanged >= if stitcher.is_blank() { 5 } else { AIMS.len() };
            }
            Step::Back(_) => {
                // The end of the page bounced. Once may also be something else.
                bounces += 1;
                done = bounces >= 2;
            }
            Step::NoMatch => {
                problem = Some(
                    "Stopped early: the next part could not be matched reliably. \
                     What is shown is correct.",
                );
                done = true;
            }
            Step::Full => {
                problem = Some("Stopped at the height limit.");
                done = true;
            }
        }
        map = report(&stitcher);
    }

    let notes = stitcher.notes();
    let mut messages: Vec<&str> = problem.into_iter().collect();
    if stopped() {
        messages.push("Stopped before the end of the page.");
    }
    let remark = if !moved && problem.is_none() && !stopped() {
        Some("the page did not scroll")
    } else if notes.fixed_side {
        Some("parts that do not scroll may repeat")
    } else if notes.moving {
        Some("something moved during the capture")
    } else if notes.estimated {
        Some("the height of a blank part is estimated")
    } else {
        None
    };
    let note = (!messages.is_empty()).then(|| messages.join(" "));
    Ok(stitcher.finish().map(|frame| Shot {
        frame: Arc::new(frame),
        scale,
        note,
        remark,
        map: Some(map),
    }))
}

/// Scrolling is only safe while the window is where we left it, with nothing on top.
fn check_target(window: &Window, aim: CGPoint) -> Result<(), &'static str> {
    let windows = target::windows();
    let now = windows
        .iter()
        .find(|w| w.id == window.id)
        .ok_or("Stopped early: the window was closed or hidden.")?;
    if now.bounds != window.bounds {
        return Err("Stopped early: the window was moved or resized.");
    }
    match target::front_at(&windows, aim) {
        Some(top) if top.pid == window.pid => Ok(()),
        _ => Err("Stopped early: another window covered the page."),
    }
}

#[cfg(test)]
mod tests;

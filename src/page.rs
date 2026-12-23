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
use crate::stitch::{Frame, Step, Stitcher, looks_same};
use crate::target::{self, Window};
use crate::thumbnail::Thumbnail;

const THUMBNAIL_WIDTH: usize = 360;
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

struct Page<'a> {
    camera: Camera,
    crop: PixelRect,
    stop: &'a AtomicBool,
    /// Give the page more time to load.
    slow: bool,
}

impl Page<'_> {
    fn scrollbar(&self) -> usize {
        (SCROLLBAR * self.camera.scale) as usize
    }

    /// Captures until two pictures in a row are the same. If `before` is given, it first waits a
    /// moment for the view to become different from it.
    fn settled(&self, before: Option<&Frame>) -> Result<Frame, CaptureError> {
        // How long to wait for a reaction, how long nothing may change, and when to give up.
        let (react, quiet, give_up) = if self.slow {
            (1500, 700, 6000)
        } else {
            (500, 0, 2000)
        };
        let start = Instant::now();
        let mut last_change = start;
        let mut last: Option<Frame> = None;
        loop {
            sleep(Duration::from_millis(60));
            let now = self.camera.take(Some(self.crop))?;
            let same = |other: &Frame| looks_same(other, &now, self.scrollbar());
            let reacted =
                start.elapsed() > Duration::from_millis(react) || !before.is_some_and(same);
            let steady = last.as_ref().is_some_and(same);
            if !steady {
                last_change = Instant::now();
            }
            let steady = steady && last_change.elapsed() >= Duration::from_millis(quiet);
            let give_up = start.elapsed() > Duration::from_millis(give_up);
            if (reacted && steady) || give_up || self.stop.load(Ordering::Relaxed) {
                return Ok(now);
            }
            last = Some(now);
        }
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
    let stopped = || stop.load(Ordering::Relaxed);
    progress(Progress::Scrolling);
    let camera = Camera::window(window.id)?.without_child_windows();
    let scale = camera.scale;
    let crop = crop_for(&camera, window, area)?;
    let page = Page {
        camera,
        crop,
        stop,
        slow,
    };
    let mut scroller = Scroller::new(area, window.bounds);
    // Usually the middle works. If it is over something that does not scroll the page, such as a
    // map or an inner list, try closer to the sides.
    let aims =
        [0.5, 0.9, 0.1].map(|x| CGPoint::new(area.min().x + area.size.width * x, area.mid().y));
    let mut aim = 0;

    let mut view = Rc::new(page.settled(None)?);
    // One big scroll is enough for most apps, but some limit the distance per event. Do not go on
    // for long: chats load older content forever, and animated pages never look the same.
    for _ in 0..4 {
        if stopped() {
            return Ok(None);
        }
        check_target(window, aims[aim])?;
        scroller.scroll(aims[aim], 50_000, 10_000);
        let next = page.settled(Some(&view))?;
        let at_top = looks_same(&view, &next, page.scrollbar());
        view = Rc::new(next);
        if at_top {
            break;
        }
    }
    if stopped() {
        return Ok(None);
    }

    let mut stitcher = Stitcher::new(page.scrollbar(), MAX_HEIGHT);
    let mut done = stitcher.push(Rc::clone(&view), 0) == Step::Full;
    let mut problem = None;
    let mut moved = false;
    let mut unchanged = 0;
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
        while scroller.user_moved_pointer()
            && CGRectContainsPoint(panel, pointer_position())
            && !stopped()
        {
            progress(Progress::Paused);
            sleep(Duration::from_millis(100));
        }
        if stopped() {
            break;
        }
        if let Err(message) = check_target(window, aims[aim]) {
            problem = Some(message);
            break;
        }
        let distance = (stitcher.free_height() as f64 / scale * STEP)
            .round()
            .max(20.0) as i32;
        let expected = (distance as f64 * scale) as usize;
        scroller.scroll(aims[aim], -distance, 100);
        view = Rc::new(page.settled(Some(&view))?);
        if stopped() {
            break;
        }
        let mut step = stitcher.push(Rc::clone(&view), expected);
        if step == Step::NoMatch {
            // One more try with a larger overlap, which also gives late content time to load.
            let back = distance * 2 / 5;
            scroller.scroll(aims[aim], back, 100);
            view = Rc::new(page.settled(Some(&view))?);
            if stopped() {
                break;
            }
            step = stitcher.push(Rc::clone(&view), expected - (back as f64 * scale) as usize);
        }
        match step {
            Step::Started | Step::Appended(_) => {
                moved = true;
                unchanged = 0;
            }
            Step::Unchanged => {
                unchanged += 1;
                if !moved && aim + 1 < aims.len() {
                    aim += 1;
                } else {
                    // Ask twice, in case more content loads at the bottom.
                    done = unchanged >= 2;
                }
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
    } else if !moved && problem.is_none() {
        messages.push("The area did not scroll, so this is only what was visible.");
    }
    if notes.fixed_side {
        messages.push("Something beside the content did not scroll and may look repeated or cut.");
    }
    if notes.estimated {
        messages.push("The height of a blank or repeating part is estimated.");
    }
    let note = (!messages.is_empty()).then(|| messages.join(" "));
    Ok(stitcher.finish().map(|frame| Shot {
        frame: Arc::new(frame),
        scale,
        note,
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

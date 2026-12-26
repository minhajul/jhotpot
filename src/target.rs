//! Finds what to capture: the active window, and the scrollable area inside it.

use std::collections::VecDeque;
use std::ptr::{self, NonNull};
use std::thread::sleep;
use std::time::{Duration, Instant};

use objc2_app_kit::NSRunningApplication;
use objc2_application_services::{AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect,
    CGSize, ConcreteType,
};
use objc2_core_graphics::{
    CGRectContainsPoint, CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo,
    CGWindowListOption, kCGNullWindowID, kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer,
    kCGWindowNumber, kCGWindowOwnerPID,
};

/// Smallest side of a window or area worth capturing, in points.
const MIN_SIDE: f64 = 50.0;

/// A normal window on screen. Coordinates are global, in points, from the top left.
#[derive(Clone, Debug)]
pub struct Window {
    pub id: u32,
    pub pid: i32,
    pub bounds: CGRect,
}

/// Visible normal windows of other apps, front to back.
pub fn windows() -> Vec<Window> {
    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(options, kCGNullWindowID) else {
        return Vec::new();
    };
    // SAFETY: the function is documented to return an array of dictionaries with string keys.
    let list =
        unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary<CFString, CFType>>>(list) };
    let own_pid = std::process::id() as i32;
    list.iter()
        .filter_map(|info| {
            // SAFETY: the keys are constant strings.
            let (id, pid, layer, alpha, bounds) = unsafe {
                (
                    number(&info, kCGWindowNumber)?,
                    number(&info, kCGWindowOwnerPID)?,
                    number(&info, kCGWindowLayer)?,
                    number(&info, kCGWindowAlpha)?,
                    info.get(kCGWindowBounds)?.downcast::<CFDictionary>().ok()?,
                )
            };
            let mut rect = CGRect::ZERO;
            // SAFETY: both pointers are valid for the call.
            let valid = unsafe { CGRectMakeWithDictionaryRepresentation(Some(&bounds), &mut rect) };
            let window = Window {
                id: id as u32,
                pid: pid as i32,
                bounds: rect,
            };
            (valid && layer == 0.0 && alpha > 0.0 && window.pid != own_pid && large(rect))
                .then_some(window)
        })
        .collect()
}

pub fn number(info: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<f64> {
    info.get(key)?.downcast::<CFNumber>().ok()?.as_f64()
}

fn large(rect: CGRect) -> bool {
    rect.size.width >= MIN_SIDE && rect.size.height >= MIN_SIDE
}

/// The front window of the app `front_pid`, or the front window of any other app if that one has
/// none (for example when a Jhotpot preview is in front).
pub fn active_window(front_pid: Option<i32>) -> Option<Window> {
    let windows = windows();
    windows
        .iter()
        .find(|w| Some(w.pid) == front_pid)
        .or(windows.first())
        .cloned()
}

/// The front window at a point, from a list made by [`windows`].
pub fn front_at(windows: &[Window], point: CGPoint) -> Option<&Window> {
    windows
        .iter()
        .find(|w| CGRectContainsPoint(w.bounds, point))
}

pub fn intersection(a: CGRect, b: CGRect) -> CGRect {
    let (x0, y0) = (a.min().x.max(b.min().x), a.min().y.max(b.min().y));
    let (x1, y1) = (a.max().x.min(b.max().x), a.max().y.min(b.max().y));
    let size = CGSize::new((x1 - x0).max(0.0), (y1 - y0).max(0.0));
    CGRect::new(CGPoint::new(x0, y0), size)
}

/// Reads an attribute, or `None` if it is missing or has another type.
fn attribute<T: ConcreteType>(element: &AXUIElement, name: &'static str) -> Option<CFRetained<T>> {
    let mut value: *const CFType = ptr::null();
    // SAFETY: the out pointer is valid. On success it holds an object that we own.
    let value = unsafe {
        let error = element
            .copy_attribute_value(&CFString::from_static_str(name), NonNull::from(&mut value));
        if error != AXError::Success {
            return None;
        }
        CFRetained::from_raw(NonNull::new(value.cast_mut())?)
    };
    value.downcast().ok()
}

fn frame(element: &AXUIElement) -> Option<CGRect> {
    let (mut origin, mut size) = (CGPoint::ZERO, CGSize::ZERO);
    // SAFETY: each value type matches the type of the variable it is written to, and `value`
    // reports `false` when the attribute holds something else.
    let valid = unsafe {
        attribute::<AXValue>(element, "AXPosition")?
            .value(AXValueType::CGPoint, NonNull::from(&mut origin).cast())
            && attribute::<AXValue>(element, "AXSize")?
                .value(AXValueType::CGSize, NonNull::from(&mut size).cast())
    };
    valid.then_some(CGRect::new(origin, size))
}

fn elements(element: &AXUIElement, name: &'static str) -> Vec<CFRetained<AXUIElement>> {
    let Some(list) = attribute::<CFArray>(element, name) else {
        return Vec::new();
    };
    // SAFETY: every member of a CFArray returned by this API is a CF object. The actual type is
    // checked by the downcast.
    let list = unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(list) };
    list.iter().filter_map(|e| e.downcast().ok()).collect()
}

/// Containers that never hold a page but can have thousands of children.
const SKIPPED_ROLES: [&str; 10] = [
    "AXTable",
    "AXOutline",
    "AXList",
    "AXBrowser",
    "AXTextArea",
    "AXStaticText",
    "AXButton",
    "AXToolbar",
    "AXMenuBar",
    "AXScrollBar",
];

#[derive(Default)]
struct Areas {
    web: Option<CGRect>,
    scroll: Option<CGRect>,
    /// Everything else, because toolbars can lie on top of a page.
    others: Vec<CGRect>,
}

impl Areas {
    /// Where the page can be seen: below the toolbars that cover its upper edge.
    fn visible(&self, area: CGRect) -> CGRect {
        below_bars(area, &self.others)
    }
}

/// Cuts off the upper part of `area` that is under bars. In Safari and other apps, pages continue
/// under a see-through toolbar, and there can be several bars below each other.
fn below_bars(area: CGRect, others: &[CGRect]) -> CGRect {
    /// Bars may be a point apart.
    const GAP: f64 = 2.0;
    let mut bars: Vec<CGRect> = others
        .iter()
        .copied()
        .filter(|bar| {
            let shared = intersection(*bar, area).size;
            shared.width >= area.size.width * 0.6 && bar.size.height <= area.size.height * 0.25
        })
        .collect();
    bars.sort_by(|a, b| a.min().y.total_cmp(&b.min().y));
    let mut top = area.min().y;
    for bar in bars {
        if bar.min().y <= top + GAP {
            top = top.max(bar.max().y);
        }
    }
    // That much is not a bar.
    if top - area.min().y > area.size.height / 3.0 {
        return area;
    }
    let size = CGSize::new(area.size.width, area.max().y - top);
    CGRect::new(CGPoint::new(area.min().x, top), size)
}

/// Searches a window breadth first for the largest visible web page and scroll area.
fn search(window: &AXUIElement, bounds: CGRect) -> Areas {
    let area = |r: CGRect| r.size.width * r.size.height;
    let keep_larger = |slot: &mut Option<CGRect>, rect: CGRect| {
        if large(rect) && slot.is_none_or(|old| area(old) < area(rect)) {
            *slot = Some(rect);
        }
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut found = Areas::default();
    // With each group of children goes what is visible of their parent, and the scroll areas around
    // it: the outermost one, and how many there are.
    let none = None::<(CGRect, usize)>;
    let mut queue = VecDeque::from([(elements(window, "AXChildren"), bounds, none)]);
    while let Some((children, clip, around)) = queue.pop_front() {
        for child in children {
            if Instant::now() > deadline {
                return found;
            }
            let Some(role) = attribute::<CFString>(&child, "AXRole").map(|r| r.to_string()) else {
                continue;
            };
            let skipped = SKIPPED_ROLES.contains(&role.as_str());
            if skipped && around.is_some() {
                continue;
            }
            // A page can report its full height, so clip everything to what contains it.
            // Elements without a useful frame do not clip.
            let visible = frame(&child).map(|f| intersection(f, clip));
            let mut inside = around;
            match role.as_str() {
                "AXWebArea" => {
                    // Every page has a scroll area of its own. One more around that is what scrolls,
                    // such as a mail conversation with a page for each message.
                    let page = match around {
                        Some((outermost, 2..)) => outermost,
                        _ => visible.unwrap_or(clip),
                    };
                    keep_larger(&mut found.web, page);
                    continue;
                }
                "AXScrollArea" => {
                    let area = visible.unwrap_or(clip);
                    keep_larger(&mut found.scroll, area);
                    inside = Some(around.map_or((area, 1), |(outer, n)| (outer, n + 1)));
                }
                _ if around.is_none() => found.others.extend(visible),
                _ => {}
            }
            if skipped {
                continue;
            }
            let clip = visible.filter(|&v| large(v)).unwrap_or(clip);
            queue.push_back((elements(&child, "AXChildren"), clip, inside));
        }
    }
    found
}

fn set_flag(app: &AXUIElement, name: &'static str, on: bool) -> bool {
    // SAFETY: a boolean is the documented type of the attributes this is used with.
    let error =
        unsafe { app.set_attribute_value(&CFString::from_static_str(name), CFBoolean::new(on)) };
    error == AXError::Success
}

const CHROMIUM_BROWSERS: [&str; 7] = [
    "com.google.Chrome",
    "org.chromium.Chromium",
    "com.microsoft.edgemac",
    "com.brave.Browser",
    "com.vivaldi.Vivaldi",
    "com.operasoftware.Opera",
    "company.thebrowser",
];

const OTHER_BROWSERS: [&str; 5] = [
    "com.apple.Safari",
    "org.mozilla",
    "app.zen-browser",
    "com.duckduckgo.macos.browser",
    "com.kagi.kagimacOS",
];

fn is_one_of(window: &Window, bundle_ids: &[&str]) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(window.pid)
        .and_then(|app| app.bundleIdentifier())
        .is_some_and(|id| {
            let id = id.to_string();
            bundle_ids.iter().any(|known| id.starts_with(known))
        })
}

pub fn is_browser(window: &Window) -> bool {
    is_one_of(window, &CHROMIUM_BROWSERS) || says_where_the_page_is(window)
}

/// Whether the place of a page in this app moves while it scrolls. Then it tells exactly where the
/// page starts, but only at the top.
pub fn says_where_the_page_is(window: &Window) -> bool {
    is_one_of(window, &OTHER_BROWSERS)
}

/// The main scrollable area of a window: the largest web page if there is one, otherwise the
/// largest scroll area. Talks to the other app, so call it from a worker thread.
pub fn find_scroll_area(window: &Window) -> Option<CGRect> {
    let found = find_areas(window)?;
    let area = found.web.or(found.scroll)?;
    Some(found.visible(area))
}

/// The visible part of the web page in a window. Call it from a worker thread.
pub fn find_web_page(window: &Window) -> Option<CGRect> {
    let found = find_areas(window)?;
    Some(found.visible(found.web?))
}

/// Chromium waits for two seconds before it starts to describe its pages, and needs some time to
/// do so on large ones.
const PAGE_WAIT: Duration = Duration::from_secs(6);
/// Other browsers do so by themselves, but the first answers can come before the page is ready.
const SHORT_WAIT: Duration = Duration::from_secs(2);

fn find_areas(window: &Window) -> Option<Areas> {
    // SAFETY: creating the elements has no preconditions. The timeout applies to all elements
    // when set on the system-wide one, so a hanging app cannot block us for long.
    let app = unsafe {
        AXUIElement::new_system_wide().set_messaging_timeout(1.0);
        AXUIElement::new_application(window.pid)
    };
    let find_window = || {
        let near = |a: f64, b: f64| (a - b).abs() < 3.0;
        elements(&app, "AXWindows")
            .into_iter()
            .find(|w| {
                frame(w).is_some_and(|f| {
                    near(f.origin.x, window.bounds.origin.x)
                        && near(f.origin.y, window.bounds.origin.y)
                        && near(f.size.width, window.bounds.size.width)
                        && near(f.size.height, window.bounds.size.height)
                })
            })
            .or_else(|| attribute::<AXUIElement>(&app, "AXFocusedWindow"))
    };
    // Chromium gets its toolbar ready for assistive apps when one asks for this.
    let _ = attribute::<CFString>(&app, "AXRole");
    let mut found = search(&*find_window()?, window.bounds);
    if found.web.is_some() {
        return Some(found);
    }
    let wait = |found: &mut Areas, limit: Duration| {
        let deadline = Instant::now() + limit;
        while found.web.is_none() && Instant::now() < deadline {
            sleep(Duration::from_millis(250));
            if let Some(ax_window) = find_window() {
                *found = search(&ax_window, window.bounds);
            }
        }
    };
    // Chromium only describes its pages when asked. Browsers have a switch for assistive apps, and
    // may report an error although it worked. Electron apps have their own switch.
    let switch = if is_one_of(window, &CHROMIUM_BROWSERS) {
        set_flag(&app, "AXEnhancedUserInterface", true);
        "AXEnhancedUserInterface"
    } else if set_flag(&app, "AXManualAccessibility", true) {
        "AXManualAccessibility"
    } else {
        if is_browser(window) {
            wait(&mut found, SHORT_WAIT);
        }
        return Some(found);
    };
    wait(&mut found, PAGE_WAIT);
    // It makes the browser slower, so do not leave it on. But do for a minute, because the next
    // capture is quick then.
    let pid = window.pid;
    std::thread::spawn(move || {
        sleep(Duration::from_secs(60));
        // SAFETY: no preconditions. If the app has quit, nothing happens.
        let app = unsafe { AXUIElement::new_application(pid) };
        set_flag(&app, switch, false);
    });
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> CGRect {
        CGRect::new(CGPoint::new(x, y), CGSize::new(width, height))
    }

    #[test]
    fn a_page_starts_below_the_bars_on_top_of_it() {
        let page = rect(100.0, 50.0, 1000.0, 700.0);
        let toolbar = rect(100.0, 50.0, 1000.0, 52.0);
        let tabs = rect(100.0, 102.0, 1000.0, 36.0);
        let below = |top: f64| rect(100.0, top, 1000.0, 750.0 - top);
        assert_eq!(below_bars(page, &[]), page);
        assert_eq!(below_bars(page, &[toolbar]), below(102.0));
        // In any order, and also if it starts higher than the page.
        let high = rect(0.0, 20.0, 1200.0, 60.0);
        assert_eq!(below_bars(page, &[tabs, toolbar]), below(138.0));
        assert_eq!(below_bars(page, &[high]), below(80.0));
    }

    #[test]
    fn what_is_not_a_bar_on_top_changes_nothing() {
        let page = rect(100.0, 50.0, 1000.0, 700.0);
        for other in [
            // The window, a sidebar, a button, something in the middle, a toolbar that ends where
            // the page starts, and one at the bottom.
            rect(100.0, 50.0, 1000.0, 700.0),
            rect(100.0, 50.0, 250.0, 700.0),
            rect(110.0, 60.0, 30.0, 30.0),
            rect(100.0, 300.0, 1000.0, 40.0),
            rect(100.0, 0.0, 1000.0, 50.0),
            rect(100.0, 710.0, 1000.0, 40.0),
        ] {
            assert_eq!(below_bars(page, &[other]), page, "{other:?}");
        }
        // Too much of the page.
        let bars = [
            rect(100.0, 50.0, 1000.0, 170.0),
            rect(100.0, 220.0, 1000.0, 170.0),
        ];
        assert_eq!(below_bars(page, &bars), page);
    }
}

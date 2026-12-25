//! One capture in the window: the picture with its drawing, its map and its warning.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSButton, NSView};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};

use crate::capture::Shot;
use crate::drawing::PictureView;
use crate::look;
use crate::marks::{Style, Version, flatten};
use crate::stitch::Frame;
use crate::viewer::{MAP_WIDTH, MapView, banner, needs_map, scroll_view};

pub struct Document {
    /// Of its card in the stack.
    pub id: usize,
    /// When the file it was read from had been changed last. `None` for a new capture.
    pub modified: Cell<Option<SystemTime>>,
    pub frame: Arc<Frame>,
    pub scale: f64,
    pub picture: Retained<PictureView>,
    /// Everything there is to see of it.
    pub view: Retained<NSView>,
    pub remark: &'static str,
    /// Version of the drawing that was copied or saved last. A file starts with version 0, which is
    /// no drawing. `None` if there is only this one here.
    pub exported: Cell<Option<usize>>,
    /// Version of the drawing that is in a file. A copy on the clipboard is soon gone.
    pub saved: Cell<usize>,
    /// The drawing that its own file shows, on top of `frame`. Different after saving a copy.
    pub in_file: RefCell<Version>,
}

/// A capture at one moment, to send to a worker thread.
pub struct Snapshot {
    pub scale: f64,
    pub drawing: Version,
    frame: Arc<Frame>,
}

impl Snapshot {
    /// The picture with everything the user did to it. This is slow.
    pub fn picture(&self) -> Result<Arc<Frame>, String> {
        flatten(&self.frame, self.scale, &self.drawing)
    }
}

impl Document {
    /// Size of what is kept of the picture, for the subtitle.
    pub fn size(&self) -> String {
        let (width, height) = self.picture.size();
        format!(
            "{} × {} px",
            look::thousands(width),
            look::thousands(height)
        )
    }

    /// `space` is the size of its place in the window. `target` closes the warning.
    pub fn new(
        mtm: MainThreadMarker,
        id: usize,
        modified: Option<SystemTime>,
        shot: Shot,
        space: CGSize,
        style: Style,
        target: &AnyObject,
    ) -> Rc<Self> {
        let Shot {
            frame,
            scale,
            note,
            remark,
            map,
        } = shot;
        let whole = CGRect::new(CGPoint::ZERO, space);
        let view = NSView::initWithFrame(NSView::alloc(mtm), whole);
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let mut height = space.height;
        if let Some(note) = note {
            let banner = banner(mtm, &note, space.width, target);
            height -= banner.frame().size.height;
            banner.setFrameOrigin(CGPoint::new(0.0, height));
            view.addSubview(&banner);
        }
        // Only worth its space if there is a lot to scroll.
        let map = map.filter(|_| needs_map(frame.height as f64 / scale, height));
        let map_width = if map.is_some() { MAP_WIDTH } else { 0.0 };
        let picture = PictureView::new(mtm, frame.clone(), scale, style);
        let area = CGSize::new(space.width - map_width, height);
        let scroll = scroll_view(mtm, &picture, CGRect::new(CGPoint::ZERO, area));
        view.addSubview(&scroll);
        if let Some(map) = map {
            let place = CGRect::new(
                CGPoint::new(area.width, 0.0),
                CGSize::new(map_width, height),
            );
            view.addSubview(&MapView::new(mtm, map, scroll, place));
        }
        Rc::new(Self {
            id,
            modified: Cell::new(modified),
            frame,
            scale,
            picture,
            view,
            remark: remark.unwrap_or_default(),
            exported: Cell::new(modified.map(|_| 0)),
            saved: Cell::new(0),
            in_file: RefCell::default(),
        })
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            scale: self.scale,
            drawing: self.picture.drawing(),
            frame: self.frame.clone(),
        }
    }

    // These end typing, so don't call them while something is borrowed.

    /// Whether its own file, if it has one, looks the way this does.
    pub fn is_as_in_file(&self) -> bool {
        self.picture.drawing().looks_like(&self.in_file.borrow())
    }

    /// Whether there is something new since it was copied or saved.
    pub fn has_unsaved_changes(&self) -> bool {
        self.is_new_since(self.exported.get().unwrap_or(0))
    }

    /// Whether the drawing would be gone without this.
    pub fn is_needed(&self) -> bool {
        self.is_new_since(self.saved.get())
    }

    fn is_new_since(&self, version: usize) -> bool {
        !self.is_as_in_file() && self.picture.drawing().id != version
    }
}

/// Removes the warning that `button` is on. What ended below it goes up to its upper edge.
pub fn close_banner(button: &NSButton) {
    // SAFETY: called on the main thread; the views are retained while in use.
    let Some(banner) = (unsafe { button.superview() }) else {
        return;
    };
    // SAFETY: as above.
    let Some(view) = (unsafe { banner.superview() }) else {
        return;
    };
    let bottom = banner.frame().min().y;
    banner.removeFromSuperview();
    for part in view.subviews().iter() {
        let mut frame = part.frame();
        if (frame.max().y - bottom).abs() < 1.0 {
            frame.size.height = view.bounds().size.height - frame.origin.y;
            part.setFrame(frame);
        }
    }
}

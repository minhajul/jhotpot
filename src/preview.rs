//! The window for captures: the stack of all of them at the left, the chosen one next to it, and a
//! toolbar with the drawing tools, Save and Copy.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use block2::RcBlock;
use dispatch2::MainThreadBound;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSAppearanceCustomization,
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBezelStyle, NSButton, NSColor, NSEvent,
    NSImage, NSImageSymbolConfiguration, NSMenu, NSMenuToolbarItem, NSModalResponse,
    NSModalResponseOK, NSSavePanel, NSScreen, NSSegmentSwitchTracking, NSSegmentedControl,
    NSTextField, NSToolbar, NSToolbarDelegate, NSToolbarDisplayMode,
    NSToolbarFlexibleSpaceItemIdentifier, NSToolbarItem, NSToolbarItemVisibilityPriorityHigh,
    NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask, NSWindowToolbarStyle, NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSArray, NSNotification, NSObject, NSObjectProtocol, NSSet, NSString, NSURL, ns_string,
};
use objc2_uniform_type_identifiers::UTType;

use crate::capture::{PixelRect, Shot};
use crate::document::{self, Document, Snapshot};
use crate::drawing::{Mode, PictureView, TOOLS};
use crate::export::{self, Format};
use crate::library::{self, Saved};
use crate::look::{self, Card, Color, symbol};
use crate::marks::{Style, Tool, Version};
use crate::permissions::{activate, confirm, show_error};
use crate::settings::Settings;
use crate::stack::{Entry, STACK_WIDTH, StackView, THUMBNAIL};
use crate::stitch::Frame;
use crate::text;
use crate::threads::{Work, later, on_main, run_in_background};
use crate::thumbnail::small;
use crate::viewer::{MAP_WIDTH, needs_map};

/// Bytes in memory. Larger files are only read when they are selected.
const AHEAD_LIMIT: usize = 100_000_000;
const MIN_SIZE: CGSize = CGSize::new(900.0, 460.0);

const COLORS: [(&str, Color); 6] = [
    ("Red", (0.90, 0.16, 0.14)),
    ("Yellow", (1.00, 0.78, 0.00)),
    ("Green", (0.13, 0.65, 0.30)),
    ("Blue", (0.05, 0.42, 0.95)),
    ("Black", (0.00, 0.00, 0.00)),
    ("White", (1.00, 1.00, 1.00)),
];
const WIDTHS: [(&str, f64); 3] = [("Thin", 2.0), ("Medium", 4.0), ("Thick", 7.0)];

/// The rows of choices in the toolbar, used as their tags.
#[derive(Clone, Copy)]
enum Row {
    Tool,
    Color,
    Width,
}

thread_local! {
    /// The window while it is open. Main thread only, like everything in it.
    static OPEN: RefCell<Option<Retained<Preview>>> = const { RefCell::new(None) };
}

/// Shows a finished capture on top of the stack.
pub fn show(mtm: MainThreadMarker, shot: Shot) {
    let size = CGSize::new(
        shot.frame.width as f64 / shot.scale,
        shot.frame.height as f64 / shot.scale,
    );
    let preview = open_window(mtm, size);
    preview.add(shot);
    preview.bring_to_front();
}

/// Shows the captures that were saved before.
pub fn show_stack(mtm: MainThreadMarker) {
    let preview = open_window(mtm, CGSize::new(1000.0, 640.0));
    preview.refresh();
    preview.bring_to_front();
}

/// The window, made for a picture of the given size if it is not open yet.
fn open_window(mtm: MainThreadMarker, picture: CGSize) -> Retained<Preview> {
    let open = OPEN.with_borrow(Clone::clone);
    open.unwrap_or_else(|| {
        let preview = Preview::new(mtm, picture);
        OPEN.with_borrow_mut(|open| *open = Some(preview.clone()));
        preview
    })
}

pub fn window() -> Option<Retained<NSWindow>> {
    OPEN.with_borrow(|open| open.as_ref().map(|p| p.ivars().window.clone()))
}

/// One card of the stack.
struct Item {
    id: usize,
    /// `None` until it is saved.
    file: Option<Saved>,
    /// Files are read when they are chosen or next to the chosen one, and let go afterwards unless
    /// something was drawn.
    document: Option<Rc<Document>>,
    /// The file cannot be read, or is too large to do that just in case.
    passed: bool,
    /// The file as it was when the picture on the card was made from it.
    pictured: Option<Saved>,
}

impl Item {
    fn new(id: usize) -> Self {
        Self {
            id,
            file: None,
            document: None,
            passed: false,
            pictured: None,
        }
    }

    /// The only one there is, neither copied nor saved.
    fn is_only_here(&self) -> bool {
        let exported = |d: &Rc<Document>| d.exported.get().is_some();
        self.file.is_none() && !self.document.as_ref().is_some_and(exported)
    }
}

struct PreviewIvars {
    window: Retained<NSWindow>,
    stack: Retained<StackView>,
    /// From the top of the stack down: first what is not saved, then files, newest first.
    items: RefCell<Vec<Item>>,
    next_id: Cell<usize>,
    /// The capture in view. Not the selected one while that is still being read.
    current: RefCell<Option<Rc<Document>>>,
    /// Where the chosen capture is shown.
    place: Retained<NSView>,
    /// Text for when there is nothing to show.
    empty: Retained<NSTextField>,
    tools: Retained<NSSegmentedControl>,
    colors: Retained<NSSegmentedControl>,
    widths: Retained<NSSegmentedControl>,
    /// Holds colours and widths. Only visible while they make a difference.
    styles: Retained<Card>,
    copy_button: Retained<NSButton>,
    /// A message over the picture.
    toast: RefCell<Option<Retained<Card>>>,
    /// Size of the picture and the hint that the subtitle was last updated for.
    shown: Cell<((usize, usize), &'static str)>,
    color: Cell<Color>,
    width: Cell<f64>,
    /// An export is running or its dialog is open.
    busy: Cell<bool>,
    closed: Cell<bool>,
    /// A search for files is running.
    finding: Cell<bool>,
    /// Files have changed since it started.
    outdated: Cell<bool>,
    /// A picture for a card is being loaded.
    loading: Cell<bool>,
    /// Items that are being read.
    reading: RefCell<Vec<usize>>,
    /// The last capture that was written to be dragged. `None` while a file itself is dragged.
    dragged: RefCell<Option<Dragged>>,
}

/// A capture that has no file that looks like it, so one is written to be dragged.
struct Dragged {
    document: Weak<Document>,
    /// Of its drawing.
    version: usize,
    /// `None` until it is written.
    file: Option<PathBuf>,
}

impl Dragged {
    fn is(&self, document: &Rc<Document>, version: usize) -> bool {
        self.document.as_ptr() == Rc::as_ptr(document) && self.version == version
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PreviewIvars]
    #[name = "JhotpotPreview"]
    /// Owns the window and handles its buttons.
    struct Preview;

    unsafe impl NSObjectProtocol for Preview {}

    // SAFETY: the signature matches the protocol.
    unsafe impl NSWindowDelegate for Preview {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _: &NSWindow) -> bool {
            self.may_lose("Close")
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _: &NSNotification) {
            self.ivars().closed.set(true);
            let closed = OPEN.with_borrow_mut(Option::take);
            // Released later, because this object must survive the call it is in.
            let closed = MainThreadBound::new(closed, self.mtm());
            on_main(move |_| drop(closed));
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _: &NSNotification) {
            // Files may have come or gone in the meantime.
            self.refresh();
        }
    }

    // SAFETY: the signatures match the protocol.
    unsafe impl NSToolbarDelegate for Preview {
        #[unsafe(method_id(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:))]
        fn item(
            &self,
            _: &NSToolbar,
            identifier: &NSString,
            _: bool,
        ) -> Option<Retained<NSToolbarItem>> {
            self.toolbar_item(identifier)
        }

        #[unsafe(method_id(toolbarDefaultItemIdentifiers:))]
        fn default_items(&self, _: &NSToolbar) -> Retained<NSArray<NSString>> {
            NSArray::from_slice(&toolbar_items())
        }

        #[unsafe(method_id(toolbarAllowedItemIdentifiers:))]
        fn allowed_items(&self, _: &NSToolbar) -> Retained<NSArray<NSString>> {
            NSArray::from_slice(&toolbar_items())
        }
    }

    // Button actions, all with the standard signature.
    impl Preview {
        // Named like the standard action, so Cmd+C in the hidden Edit menu copies the picture,
        // or the selected text while typing.
        #[unsafe(method(copy:))]
        fn copy_image(&self, _: Option<&AnyObject>) {
            self.copy();
        }

        #[unsafe(method(copyText:))]
        fn copy_all_text(&self, _: Option<&AnyObject>) {
            self.copy_text(None);
        }

        #[unsafe(method(readArea:))]
        fn read_area(&self, _: Option<&AnyObject>) {
            if let Some(picture) = self.picture()
                && !self.copy_text(picture.area())
            {
                picture.clear_area();
            }
        }

        #[unsafe(method(savePng:))]
        fn save_png(&self, _: Option<&AnyObject>) {
            self.save(Format::Png);
        }

        #[unsafe(method(savePdf:))]
        fn save_pdf(&self, _: Option<&AnyObject>) {
            self.save(Format::Pdf(Settings::load().paper));
        }

        #[unsafe(method(chooseToolWithKey:))]
        fn choose_tool_with_key(&self, key: &NSString) {
            let key = key.to_string().to_lowercase();
            if let Some(index) = TOOLS.iter().position(|tool| key.starts_with(tool.0)) {
                self.choose_tool(index);
            } else if self.picture().is_some_and(|p| p.deselect()) {
                // Esc goes back step by step: selection, tool, window.
            } else if self.picture().is_some_and(|p| p.has_tool()) {
                self.choose_tool(0);
            } else {
                self.ivars().window.performClose(None);
            }
        }

        #[unsafe(method(validateToolbarItem:))]
        fn validate(&self, item: &NSToolbarItem) -> bool {
            let picture = self.picture();
            match item.itemIdentifier().to_string().as_str() {
                "undo" => picture.is_some_and(|p| p.can_undo()),
                "redo" => picture.is_some_and(|p| p.can_redo()),
                // Also what cannot be read can go.
                "remove" => self.ivars().stack.selected().is_some(),
                _ => picture.is_some(),
            }
        }

        #[unsafe(method(captureChosen:))]
        fn capture_chosen(&self, _: Option<&AnyObject>) {
            self.show_selected();
        }

        #[unsafe(method(stackScrolled:))]
        fn stack_scrolled(&self, _: Option<&AnyObject>) {
            self.load_pictures();
        }

        #[unsafe(method(dragCapture:))]
        fn drag_capture(&self, event: &NSEvent) {
            self.drag_selected(event);
        }

        #[unsafe(method(captureDropped:))]
        fn capture_dropped(&self, _: Option<&AnyObject>) {
            // Another app has it now, just like after copying.
            if let Some(dragged) = &*self.ivars().dragged.borrow()
                && let Some(document) = dragged.document.upgrade()
            {
                document.exported.set(Some(dragged.version));
            }
        }

        #[unsafe(method(showInFinder:))]
        fn show_in_finder(&self, _: Option<&AnyObject>) {
            let file = self.ivars().stack.selected().and_then(|id| self.file_of(id));
            if let Some(url) = file.and_then(NSURL::from_file_path) {
                let urls = NSArray::from_retained_slice(&[url]);
                NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&urls);
            }
        }

        #[unsafe(method(removeCapture:))]
        fn remove_capture(&self, _: Option<&AnyObject>) {
            self.remove_selected();
        }

        // Cmd+Delete. Named like the standard action, so that it is for the text while typing.
        #[unsafe(method(deleteToBeginningOfLine:))]
        fn delete(&self, _: Option<&AnyObject>) {
            let window = &self.ivars().window;
            if window.attachedSheet().is_some() {
                // Meant for the name of the file, not for what is behind the dialog.
            } else if self.picture().is_some_and(|picture| picture.remove_selection()) {
                // Next time it is for the capture.
            } else if !self.is_opening() {
                self.remove_selected();
            }
        }

        #[unsafe(method(closeBanner:))]
        fn close_banner(&self, button: &NSButton) {
            document::close_banner(button);
        }

        #[unsafe(method(undoMark:))]
        fn undo_mark(&self, _: Option<&AnyObject>) {
            if let Some(picture) = self.picture() {
                picture.undo();
            }
        }

        #[unsafe(method(redoMark:))]
        fn redo_mark(&self, _: Option<&AnyObject>) {
            if let Some(picture) = self.picture() {
                picture.redo();
            }
        }

        #[unsafe(method(chooseStyle:))]
        fn choose_style(&self, control: &NSSegmentedControl) {
            let ivars = self.ivars();
            let index = control.selectedSegment().max(0) as usize;
            let row = control.tag();
            if row == Row::Tool as isize {
                return self.choose_tool(index);
            }
            if row == Row::Color as isize {
                ivars.color.set(COLORS[index].1);
            } else {
                ivars.width.set(WIDTHS[index].1);
            }
            if let Some(picture) = self.picture() {
                picture.set_style(self.style());
            }
        }

        /// The picture view calls this when marks or selection changed.
        #[unsafe(method(drawingChanged:))]
        fn drawing_changed(&self, _: Option<&AnyObject>) {
            let ivars = self.ivars();
            self.update_toolbar();
            let Some(picture) = self.picture() else { return };
            let style = picture.style();
            ivars.styles.setHidden(style.is_none());
            let hint = if picture.has_tool() && picture.has_selection() {
                "press V to move or change what you drew"
            } else if picture.is_cropping() {
                "drag the edges or a new area, then press Return"
            } else if picture.is_reading() {
                "drag over the text to copy"
            } else {
                ""
            };
            // Only then, to not replace a message such as that it was saved.
            let shown = (picture.size(), hint);
            if ivars.shown.replace(shown) != shown {
                self.set_status(hint);
            }
            if let Some(Style { color, width }) = style {
                ivars.color.set(color);
                ivars.width.set(width);
                let index = COLORS.iter().position(|c| c.1 == color).unwrap_or(0);
                ivars.colors.setSelectedSegment(index as isize);
                let index = WIDTHS.iter().position(|w| w.1 == width).unwrap_or(0);
                ivars.widths.setSelectedSegment(index as isize);
            }
        }
    }
);

/// Items of the toolbar, from left to right. The tools are kept in the middle.
fn toolbar_items() -> [&'static NSString; 8] {
    // SAFETY: a constant string.
    let space = unsafe { NSToolbarFlexibleSpaceItemIdentifier };
    [
        space,
        ns_string!("tools"),
        space,
        ns_string!("undo"),
        ns_string!("redo"),
        ns_string!("remove"),
        ns_string!("save"),
        ns_string!("copy"),
    ]
}

impl Preview {
    fn new(mtm: MainThreadMarker, picture: CGSize) -> Retained<Self> {
        let screen =
            NSScreen::mainScreen(mtm).map_or(CGSize::new(1280.0, 800.0), |s| s.visibleFrame().size);
        // Some air around small pictures; large ones get most of the screen.
        let fit = |picture: f64, min: f64, screen: f64| {
            (picture + 48.0).clamp(min, (screen * 0.85).max(min))
        };
        let height = fit(picture.height, MIN_SIZE.height, screen.height);
        // Long pictures have a map.
        let beside = STACK_WIDTH
            + if needs_map(picture.height, height) {
                MAP_WIDTH
            } else {
                0.0
            };
        let width = fit(picture.width + beside, MIN_SIZE.width, screen.width);
        let size = CGSize::new(width, height);
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        // SAFETY: the designated initializer, called once on a new object. We own the window
        // through `Retained`, so AppKit must not release it as well.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                CGRect::new(CGPoint::ZERO, size),
                style,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        window.setTitle(ns_string!("Captures"));
        window.setContentMinSize(MIN_SIZE);

        let (color, width) = (COLORS[0].1, WIDTHS[1].1);
        let tools = choices(
            mtm,
            Row::Tool,
            &TOOLS.map(|(_, image, name, _)| symbol(image, name)),
            &TOOLS.map(|(key, _, name, _)| format!("{name} ({})", key.to_uppercase())),
        );
        let colors = choices(
            mtm,
            Row::Color,
            &COLORS.each_ref().map(swatch),
            &COLORS.map(|(name, _)| name.to_string()),
        );
        let widths = choices(
            mtm,
            Row::Width,
            &WIDTHS.each_ref().map(dot),
            &WIDTHS.map(|(name, _)| name.to_string()),
        );
        widths.setSelectedSegment(1);
        let styles = style_card(mtm, &colors, &widths);

        let copy_button = NSButton::initWithFrame(NSButton::alloc(mtm), CGRect::ZERO);
        copy_button.setBezelStyle(NSBezelStyle::Toolbar);
        copy_button.setBezelColor(Some(&NSColor::controlAccentColor()));
        copy_button.setToolTip(Some(ns_string!("Copy the picture (Cmd+C)")));

        let stack = StackView::new(mtm);
        let place = NSView::initWithFrame(NSView::alloc(mtm), CGRect::ZERO);
        let quiet = NSColor::secondaryLabelColor();
        let empty = look::label(mtm, NOTHING, 14.0, look::regular(), &quiet);
        let this = Self::alloc(mtm).set_ivars(PreviewIvars {
            window: window.clone(),
            stack: stack.clone(),
            items: RefCell::default(),
            next_id: Cell::new(0),
            current: RefCell::default(),
            place: place.clone(),
            empty: empty.clone(),
            tools: tools.clone(),
            colors: colors.clone(),
            widths: widths.clone(),
            styles: styles.clone(),
            copy_button: copy_button.clone(),
            toast: RefCell::default(),
            shown: Cell::default(),
            color: Cell::new(color),
            width: Cell::new(width),
            busy: Cell::new(false),
            closed: Cell::new(false),
            finding: Cell::new(false),
            outdated: Cell::new(false),
            loading: Cell::new(false),
            reading: RefCell::default(),
            dragged: RefCell::default(),
        });
        // SAFETY: the designated initializer of NSObject.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        // SAFETY: this object implements the actions. It outlives the window with the controls,
        // which it owns.
        unsafe {
            for control in [&tools, &colors, &widths] {
                control.setTarget(Some(&this));
                control.setAction(Some(sel!(chooseStyle:)));
            }
            copy_button.setTarget(Some(&this));
            copy_button.setAction(Some(sel!(copy:)));
        }
        this.set_copy_title("Copy");
        window.setDelegate(Some(ProtocolObject::from_ref(&*this)));

        let toolbar = NSToolbar::initWithIdentifier(NSToolbar::alloc(mtm), ns_string!("preview"));
        toolbar.setDelegate(Some(ProtocolObject::from_ref(&*this)));
        toolbar.setDisplayMode(NSToolbarDisplayMode::IconOnly);
        toolbar.setAllowsUserCustomization(false);
        toolbar.setCenteredItemIdentifiers(&NSSet::from_slice(&[ns_string!("tools")]));
        window.setToolbarStyle(NSWindowToolbarStyle::Unified);
        window.setToolbar(Some(&toolbar));

        // The toolbar can change the size, so lay out what is left.
        window.setContentSize(size);
        if let Some(content) = window.contentView() {
            let space = content.bounds().size;
            content.addSubview(&stack.in_scroll_view(space.height));
            let area = CGSize::new(space.width - STACK_WIDTH, space.height);
            place.setFrame(CGRect::new(CGPoint::new(STACK_WIDTH, 0.0), area));
            place.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            content.addSubview(&place);
            let middle = |view: &NSView, y: f64| {
                let x = STACK_WIDTH + (area.width - view.frame().size.width) / 2.0;
                view.setFrameOrigin(CGPoint::new(x, y));
                content.addSubview(view);
            };
            middle(&empty, area.height / 2.0);
            empty.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewMinXMargin
                    | NSAutoresizingMaskOptions::ViewMaxXMargin
                    | NSAutoresizingMaskOptions::ViewMinYMargin
                    | NSAutoresizingMaskOptions::ViewMaxYMargin,
            );
            middle(&styles, 20.0);
            styles.setHidden(true);
        }
        this.show_document(None);
        window.center();
        this
    }

    fn bring_to_front(&self) {
        activate(self.mtm());
        let window = &self.ivars().window;
        window.makeKeyAndOrderFront(None);
        window.orderFrontRegardless();
    }

    fn picture(&self) -> Option<Retained<PictureView>> {
        let current = self.ivars().current.borrow();
        current.as_ref().map(|document| document.picture.clone())
    }

    fn style(&self) -> Style {
        Style {
            color: self.ivars().color.get(),
            width: self.ivars().width.get(),
        }
    }

    /// Whether the selected capture is not in view yet, but will be. Tells the user.
    fn is_opening(&self) -> bool {
        let selected = self.ivars().stack.selected();
        let reading = selected.is_some_and(|id| self.ivars().reading.borrow().contains(&id));
        if reading {
            let text = ns_string!("One moment, it is still being opened");
            self.ivars().window.setSubtitle(text);
        }
        reading
    }

    /// The selected capture, to copy or save it. `None` if that is not possible now.
    fn ready(&self) -> Option<Rc<Document>> {
        if self.ivars().busy.get() {
            self.set_status("one moment, the last one is not finished yet");
            return None;
        }
        let id = self.ivars().stack.selected()?;
        let document = self.document_of(id);
        if document.is_none() {
            self.is_opening();
        }
        document
    }

    fn document(&self, id: usize, modified: Option<SystemTime>, shot: Shot) -> Rc<Document> {
        let space = self.ivars().place.bounds().size;
        Document::new(self.mtm(), id, modified, shot, space, self.style(), self)
    }

    /// `f` must not call AppKit, because that may call back while the items are borrowed.
    fn with_item<T>(&self, id: usize, f: impl FnOnce(&mut Item) -> T) -> Option<T> {
        let mut items = self.ivars().items.borrow_mut();
        items.iter_mut().find(|item| item.id == id).map(f)
    }

    fn document_of(&self, id: usize) -> Option<Rc<Document>> {
        self.with_item(id, |item| item.document.clone())?
    }

    fn file_of(&self, id: usize) -> Option<PathBuf> {
        self.with_item(id, |item| Some(item.file.as_ref()?.path.clone()))?
    }

    fn new_id(&self) -> usize {
        self.ivars().next_id.replace(self.ivars().next_id.get() + 1)
    }

    /// Puts a new capture on top of the stack.
    fn add(&self, shot: Shot) {
        let id = self.new_id();
        let frame = shot.frame.clone();
        let mut item = Item::new(id);
        item.document = Some(self.document(id, None, shot));
        self.ivars().items.borrow_mut().insert(0, item);
        self.update_stack();
        self.ivars().stack.select(Some(id));
        self.show_selected();

        let this = MainThreadBound::new(self.retain(), self.mtm());
        run_in_background(move || {
            // Only the top of it is visible on a card.
            let (width, height) = THUMBNAIL;
            let picture = small(&frame, width, frame.width * height / width + 1);
            on_main(move |mtm| {
                let this = this.get(mtm);
                // Unless it was saved in the meantime, maybe with a drawing.
                if this.with_item(id, |item| item.pictured.is_none()) == Some(true) {
                    this.ivars().stack.set_picture(id, Arc::new(picture));
                }
            });
        });
    }

    fn update_stack(&self) {
        let items = self.ivars().items.borrow();
        let entry = |item: &Item| Entry {
            id: item.id,
            saved: item.file.as_ref().map(|file| file.time),
        };
        self.ivars()
            .stack
            .set_entries(items.iter().map(entry).collect());
    }

    /// Looks for files that came or went.
    fn refresh(&self) {
        if self.ivars().finding.replace(true) {
            return;
        }
        let folders = library::folders(vec![Settings::load().folder]);
        let this = MainThreadBound::new(self.retain(), self.mtm());
        run_in_background(move || {
            let found = library::find(&folders);
            on_main(move |mtm| {
                let this = this.get(mtm);
                let ivars = this.ivars();
                ivars.finding.set(false);
                if ivars.closed.get() {
                    return;
                }
                if ivars.outdated.replace(false) {
                    return this.refresh();
                }
                this.update_files(found);
            });
        });
    }

    /// Jhotpot itself has saved or removed a file. A search that is running may have missed that.
    fn files_changed(&self) {
        self.ivars().outdated.set(self.ivars().finding.get());
        self.refresh();
    }

    fn update_files(&self, found: Vec<Saved>) {
        let ivars = self.ivars();
        let old = ivars.items.take();
        let items = merge(old, found, || self.new_id());
        ivars.items.replace(items);
        self.update_stack();
        self.load_pictures();
        let selected = ivars.stack.selected();
        if selected.is_some_and(|id| self.with_item(id, |_| ()).is_some()) {
            self.let_go();
            self.read_next();
        } else {
            let first = ivars.items.borrow().first().map(|item| item.id);
            ivars.stack.select(first);
            self.show_selected();
        }
    }

    /// Loads the pictures for the cards in view, one after the other from the top down.
    fn load_pictures(&self) {
        let ivars = self.ivars();
        if ivars.closed.get() || ivars.loading.get() {
            return;
        }
        let near = ivars.stack.near_view();
        let missing = ivars
            .items
            .borrow()
            .iter()
            .enumerate()
            .find_map(|(i, item)| {
                let file = item.file.as_ref()?;
                let missing = near.contains(&i) && item.pictured.as_ref() != Some(file);
                missing.then(|| (item.id, file.clone()))
            });
        let Some((id, file)) = missing else { return };
        ivars.loading.set(true);
        let this = MainThreadBound::new(self.retain(), self.mtm());
        run_in_background(move || {
            let small = || library::thumbnail(&file.path, THUMBNAIL.0, THUMBNAIL.1);
            let picture = if file.remote { None } else { small() };
            // Also an unreadable file gets an empty card, or it would be tried again and again.
            let picture = Arc::new(picture.unwrap_or(Frame {
                width: 1,
                height: 0,
                data: Vec::new(),
            }));
            on_main(move |mtm| {
                let this = this.get(mtm);
                this.ivars().loading.set(false);
                let known = this.with_item(id, |item| item.pictured = Some(file));
                if known.is_some() {
                    this.ivars().stack.set_picture(id, picture);
                }
                this.load_pictures();
            });
        });
    }

    /// Shows the capture that is selected in the stack, as soon as it is read.
    fn show_selected(&self) {
        let selected = self.ivars().stack.selected();
        let state = selected.and_then(|id| {
            self.with_item(id, |item| {
                item.passed = false;
                (item.document.clone(), item.file.is_some())
            })
        });
        if !matches!(state, Some((None, true))) {
            self.show_document(state.and_then(|(document, _)| document));
        }
        self.read_next();
    }

    /// The selected card and the ones below and above it.
    fn near_selected(&self) -> Vec<usize> {
        let items = self.ivars().items.borrow();
        let selected = self.ivars().stack.selected();
        let Some(index) = items.iter().position(|item| Some(item.id) == selected) else {
            return Vec::new();
        };
        let near = [Some(index), index.checked_add(1), index.checked_sub(1)];
        let near = near.into_iter().flatten().filter_map(|i| items.get(i));
        near.map(|item| item.id).collect()
    }

    /// Lets go of files that were only looked at, except those next to the selected one, and of what
    /// is not in the file any more because another app has changed it.
    fn let_go(&self) {
        let ivars = self.ivars();
        let near = self.near_selected();
        let selected = ivars.stack.selected();
        let current = ivars.current.borrow().as_ref().map(|document| document.id);
        let open = |item: &Item| Some((item.document.clone()?, item.file.as_ref()?.modified));
        let open: Vec<_> = ivars.items.borrow().iter().filter_map(open).collect();
        for (document, modified) in open {
            let id = Some(document.id);
            let up_to_date = document.modified.get() == Some(modified);
            let keep = if id == selected {
                up_to_date
            } else if id == current {
                // Until the selected one is there.
                true
            } else {
                up_to_date
                    && near.contains(&document.id)
                    && document.frame.data.len() <= AHEAD_LIMIT
                    && document.is_as_in_file()
            };
            if !keep && !document.is_needed() {
                self.with_item(document.id, |item| item.document.take());
            }
        }
    }

    /// Reads the selected file if necessary. Then the ones next to it, because one of them is
    /// probably the next to be selected.
    fn read_next(&self) {
        for (i, id) in self.near_selected().into_iter().enumerate() {
            {
                let reading = self.ivars().reading.borrow();
                // The selected one does not wait for one that was only passed on the way.
                let room = if i == 0 { 3 } else { 1 };
                if reading.contains(&id) {
                    continue;
                } else if reading.len() >= room {
                    return;
                }
            }
            let file = self.with_item(id, |item| {
                let wanted = item.document.is_none() && !item.passed;
                item.file
                    .clone()
                    .filter(|file| wanted && (i == 0 || !file.remote))
            });
            if let Some(file) = file.flatten() {
                self.read(id, file, if i == 0 { usize::MAX } else { AHEAD_LIMIT });
            }
        }
    }

    fn read(&self, id: usize, file: Saved, limit: usize) {
        self.ivars().reading.borrow_mut().push(id);
        let this = MainThreadBound::new(self.retain(), self.mtm());
        run_in_background(move || {
            let shot = library::open(&file.path, limit);
            on_main(move |mtm| {
                let this = this.get(mtm);
                this.ivars()
                    .reading
                    .borrow_mut()
                    .retain(|other| *other != id);
                if !this.ivars().closed.get() {
                    this.was_read(id, file.modified, shot);
                    this.read_next();
                    if file.remote {
                        // It is here now, so its card can have a picture.
                        this.refresh();
                    }
                }
            });
        });
    }

    fn was_read(&self, id: usize, modified: SystemTime, shot: Result<Option<Shot>, String>) {
        let ivars = self.ivars();
        let selected = ivars.stack.selected() == Some(id);
        match shot {
            Ok(Some(shot)) if self.near_selected().contains(&id) => {
                let document = self.document(id, Some(modified), shot);
                self.with_item(id, |item| item.document = Some(document.clone()));
                if selected {
                    self.show_document(Some(document));
                }
            }
            // The user has gone on to another one.
            Ok(Some(_)) => {}
            // Too large to read ahead. If it was selected in the meantime, it is read after all.
            Ok(None) => {
                self.with_item(id, |item| item.passed = !selected);
            }
            Err(message) => {
                self.with_item(id, |item| item.passed = true);
                if selected {
                    self.show_document(None);
                    ivars.window.setSubtitle(&NSString::from_str(&message));
                }
            }
        }
    }

    /// Puts `new` in place of `old`, with a short fade between them.
    fn fade_to(&self, new: &NSView, old: Option<&NSView>) {
        const TIME: f64 = 0.16;
        let place = &self.ivars().place;
        let calm = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        let old = old.filter(|old| !calm && *old != new);
        // Also what is left of an earlier fade, when the user is quick.
        for view in place.subviews().iter() {
            if *view != *new && Some(&*view) != old {
                view.removeFromSuperview();
            }
        }
        // Above the old one, which stays visible until it is covered.
        place.addSubview(new);
        let Some(old) = old else {
            return new.setAlphaValue(1.0);
        };
        old.setAlphaValue(1.0);
        new.setAlphaValue(0.0);
        let view = new.retain();
        let changes = RcBlock::new(move |context: NonNull<NSAnimationContext>| {
            // SAFETY: the context is valid during the call.
            unsafe { context.as_ref() }.setDuration(TIME);
            view.animator().setAlphaValue(1.0);
        });
        let (this, old) = (self.retain(), old.retain());
        let done = RcBlock::new(move || {
            // Unless the user has gone back to it.
            let current = this.ivars().current.borrow().clone();
            if !current.is_some_and(|current| current.view == old) {
                old.removeFromSuperview();
            }
        });
        NSAnimationContext::runAnimationGroup_completionHandler(&changes, Some(&done));
    }

    /// Undo, redo and delete are only there when they can do something.
    fn update_toolbar(&self) {
        if let Some(toolbar) = self.ivars().window.toolbar() {
            toolbar.validateVisibleItems();
        }
    }

    fn show_document(&self, document: Option<Rc<Document>>) {
        let ivars = self.ivars();
        let old = ivars.current.replace(document.clone());
        ivars.empty.setHidden(!ivars.items.borrow().is_empty());
        ivars.copy_button.setEnabled(document.is_some());
        ivars.tools.setEnabled(document.is_some());
        let Some(document) = document else {
            ivars
                .place
                .subviews()
                .iter()
                .for_each(|view| view.removeFromSuperview());
            ivars.styles.setHidden(true);
            self.update_toolbar();
            return ivars.window.setSubtitle(ns_string!(""));
        };
        // The window may have another size than when it was shown last.
        document.view.setFrame(ivars.place.bounds());
        self.fade_to(&document.view, old.as_ref().map(|old| &*old.view));
        document.picture.deselect();
        document.picture.set_style(self.style());
        let mut tool = ivars.tools.selectedSegment().max(0) as usize;
        if TOOLS[tool].3 == Mode::Crop {
            // Cropping is for one picture. Its frame would be a surprise on the next one.
            tool = 0;
            ivars.tools.setSelectedSegment(0);
        }
        document.picture.set_mode(TOOLS[tool].3);
        self.set_status(document.remark);
        self.update_toolbar();
        // Keep the keyboard in the stack while the user goes through it.
        let first = ivars.window.firstResponder();
        let in_stack = first.is_some_and(|f| f.isKindOfClass(StackView::class()));
        if !in_stack {
            ivars.window.makeFirstResponder(Some(&document.picture));
        }
        self.let_go();
    }

    /// Gives the selected capture to the pointer as a file. That is its own, unless it looks different
    /// there: somebody who has covered something must not hand it out uncovered.
    fn drag_selected(&self, event: &NSEvent) {
        let ivars = self.ivars();
        let Some(id) = ivars.stack.selected() else {
            return;
        };
        let document = self.document_of(id);
        let file = self.file_of(id);
        let as_in_file = document.as_ref().is_none_or(|d| d.is_as_in_file());
        if let Some(file) = file.as_ref().filter(|_| as_in_file) {
            ivars.dragged.take();
            return ivars.stack.drag_out(file, event);
        }
        let Some(document) = document else { return };
        let snapshot = document.snapshot();
        let version = snapshot.drawing.id;
        let known = {
            let dragged = ivars.dragged.borrow();
            let same = dragged.as_ref().filter(|d| d.is(&document, version));
            same.map(|dragged| dragged.file.clone())
        };
        match known {
            // The first try is still being written.
            Some(None) => return,
            Some(Some(path)) if path.is_file() => return ivars.stack.drag_out(&path, event),
            _ => {}
        }
        ivars.dragged.replace(Some(Dragged {
            document: Rc::downgrade(&document),
            version,
            file: None,
        }));
        // It takes a moment to write it, so the dragging starts a bit later.
        self.set_status("getting ready to drag");
        let name = edited_name(file.as_deref());
        let state = MainThreadBound::new((self.retain(), document, event.retain()), self.mtm());
        run_in_background(move || {
            let picture = snapshot.picture();
            let path = picture.and_then(|p| export::save_for_drag(&p, snapshot.scale, &name));
            on_main(move |mtm| {
                let (this, document, event) = state.get(mtm);
                this.drag_ready(document, version, path, event);
            });
        });
    }

    fn drag_ready(
        &self,
        document: &Rc<Document>,
        version: usize,
        path: Result<PathBuf, String>,
        event: &NSEvent,
    ) {
        let ivars = self.ivars();
        // Unless something else was dragged in the meantime.
        let current = ivars
            .dragged
            .borrow_mut()
            .take_if(|d| d.is(document, version));
        let path = match (path, current) {
            (Err(message), _) => {
                self.set_status("");
                return show_error(self.mtm(), "The capture could not be exported", &message);
            }
            (Ok(_), None) => return,
            (Ok(path), Some(mut dragged)) => {
                dragged.file = Some(path.clone());
                ivars.dragged.replace(Some(dragged));
                path
            }
        };
        if ivars.closed.get() || ivars.stack.selected() != Some(document.id) {
            return;
        }
        if NSEvent::pressedMouseButtons() & 1 == 1 {
            self.set_status("");
            ivars.stack.drag_out(&path, event);
        } else {
            self.set_status("ready to drag now");
        }
    }

    /// Moves the selected file to the Trash, or drops a capture that is not saved.
    fn remove_selected(&self) {
        let ivars = self.ivars();
        let Some(id) = ivars.stack.selected() else {
            return;
        };
        let document = self.document_of(id);
        let drawn = document.is_some_and(|document| document.has_unsaved_changes());
        let only_here = self.with_item(id, |item| item.is_only_here()) == Some(true);
        let sure = if drawn {
            confirm_discard(self.mtm(), "Delete")
        } else {
            !only_here || confirm_unsaved(self.mtm(), 1, "Discard")
        };
        if !sure || self.file_of(id).is_some_and(|path| !self.trash(&path)) {
            return;
        }
        let next = {
            let mut items = ivars.items.borrow_mut();
            let index = items.iter().position(|item| item.id == id);
            index.and_then(|index| {
                items.remove(index);
                let last = items.len().checked_sub(1)?;
                Some(items[index.min(last)].id)
            })
        };
        self.update_stack();
        ivars.stack.select(next);
        let open = |id| self.with_item(id, |item| item.document.is_some());
        if next.and_then(open) != Some(true) {
            // What is gone does not stay in view until the next one is read.
            self.show_document(None);
        }
        self.show_selected();
        self.files_changed();
    }

    /// Returns whether it worked, and says so if not.
    fn trash(&self, path: &Path) -> bool {
        let result = library::move_to_trash(path);
        if let Err(message) = &result {
            show_error(self.mtm(), "It could not be moved to the Trash", message);
        }
        result.is_ok()
    }

    /// Whether closing or quitting is fine. Asks if work would be lost.
    fn may_lose(&self, action: &str) -> bool {
        let open = |item: &Item| item.document.clone();
        let open: Vec<_> = self
            .ivars()
            .items
            .borrow()
            .iter()
            .filter_map(open)
            .collect();
        if open.iter().any(|document| document.has_unsaved_changes()) {
            return confirm_discard(self.mtm(), action);
        }
        // Closing the only capture is how to say no to it. Several may have been forgotten.
        let items = self.ivars().items.borrow();
        let unsaved = items.iter().filter(|item| item.is_only_here()).count();
        drop(items);
        unsaved < 2 || confirm_unsaved(self.mtm(), unsaved, action)
    }

    fn choose_tool(&self, index: usize) {
        self.ivars().tools.setSelectedSegment(index as isize);
        if let Some(picture) = self.picture() {
            picture.set_mode(TOOLS[index].3);
            self.ivars().window.makeFirstResponder(Some(&picture));
        }
    }

    fn toolbar_item(&self, identifier: &NSString) -> Option<Retained<NSToolbarItem>> {
        let mtm = self.mtm();
        let plain = |label: &str, tip: &str, image: &str, action: Sel| {
            let item = NSToolbarItem::initWithItemIdentifier(NSToolbarItem::alloc(mtm), identifier);
            set_up_item(&item, label, tip, image);
            // SAFETY: this object implements the actions and outlives the toolbar.
            unsafe {
                item.setTarget(Some(self));
                item.setAction(Some(action));
            }
            item
        };
        let with_view = |label: &str, view: &NSView| {
            let item = NSToolbarItem::initWithItemIdentifier(NSToolbarItem::alloc(mtm), identifier);
            item.setLabel(&NSString::from_str(label));
            item.setView(Some(view));
            item
        };
        let name = identifier.to_string();
        let item = match name.as_str() {
            "tools" => with_view("Tools", &self.ivars().tools),
            "copy" => with_view("Copy", &self.ivars().copy_button),
            "undo" => plain(
                "Undo",
                "Undo (Cmd+Z)",
                "arrow.uturn.backward",
                sel!(undoMark:),
            ),
            "redo" => {
                let tip = "Redo (Shift+Cmd+Z)";
                plain("Redo", tip, "arrow.uturn.forward", sel!(redoMark:))
            }
            "remove" => {
                let tip = "Move to Trash (Cmd+Delete)";
                plain("Delete", tip, "trash", sel!(removeCapture:))
            }
            "save" => {
                let item = NSMenuToolbarItem::initWithItemIdentifier(
                    NSMenuToolbarItem::alloc(mtm),
                    identifier,
                );
                set_up_item(
                    &item,
                    "Save",
                    "Save as PNG (Cmd+S)",
                    "square.and.arrow.down",
                );
                let menu = NSMenu::new(mtm);
                for (title, action) in [
                    ("Save as PNG…", sel!(savePng:)),
                    ("Save as PDF…", sel!(savePdf:)),
                ] {
                    menu.addItem(&crate::own_item(mtm, self, title, action, ""));
                }
                item.setMenu(&menu);
                item.setShowsIndicator(true);
                // SAFETY: as above.
                unsafe {
                    item.setTarget(Some(self));
                    item.setAction(Some(sel!(savePng:)));
                }
                item.into_super()
            }
            _ => return None,
        };
        // In a narrow window, undo and redo are the first to move to the overflow menu.
        if matches!(name.as_str(), "tools" | "save" | "copy") {
            item.setVisibilityPriority(NSToolbarItemVisibilityPriorityHigh);
        }
        Some(item)
    }

    fn set_copy_title(&self, title: &str) {
        let button = &self.ivars().copy_button;
        button.setTitle(&NSString::from_str(title));
        button.sizeToFit();
    }

    /// What an export needs, ready to be sent to a worker thread.
    fn start_export(&self, document: Rc<Document>) -> Export {
        Export {
            snapshot: document.snapshot(),
            origin: MainThreadBound::new((self.retain(), document), self.mtm()),
            work: Work::start(),
        }
    }

    /// Shows the size of the picture and what just happened, under the title.
    fn set_status(&self, text: &str) {
        let ivars = self.ivars();
        let Some(size) = ivars.current.borrow().as_ref().map(|d| d.size()) else {
            return;
        };
        let subtitle = match text {
            "" => size,
            _ => format!("{size} · {text}"),
        };
        ivars.window.setSubtitle(&NSString::from_str(&subtitle));
    }

    /// A capture is in a PNG file now, with this drawing on it.
    fn was_saved(&self, document: &Document, path: &Path, drawing: &Version) {
        library::remember_folder(path);
        document.saved.set(drawing.id);
        let file = Saved::new(path);
        // The user may have written the same path in another way.
        let is_same = |original: &PathBuf| {
            let original = original.canonicalize().ok();
            original.is_none() || original.as_ref() == file.as_ref().map(|file| &file.path)
        };
        let original = self
            .file_of(document.id)
            .filter(|original| !is_same(original));
        let Some(original) = original else {
            // Its first file, or the same one again.
            document.in_file.replace(drawing.clone());
            document
                .modified
                .set(file.as_ref().map(|file| file.modified));
            self.with_item(document.id, |item| item.file = file);
            self.update_stack();
            return self.files_changed();
        };
        self.files_changed();
        let known = document.in_file.borrow().marks.clone();
        let mut covered = drawing.marks.iter().filter(|mark| mark.tool == Tool::Hide);
        if covered.all(|mark| known.contains(mark)) {
            return;
        }
        let text = format!(
            "“{}” is unchanged. Only the copy you just saved hides it.",
            export::file_name(&original)
        );
        let title = "The original still shows what you covered";
        if confirm(self.mtm(), title, &text, "Move Original to Trash") && self.trash(&original) {
            self.files_changed();
        }
    }

    /// Shows the outcome of an export.
    fn finished(&self, result: Result<String, String>) {
        self.ivars().busy.set(false);
        match result {
            Ok(message) => self.set_status(&message),
            Err(message) => {
                self.set_status("Not saved");
                show_error(self.mtm(), "The capture could not be exported", &message);
            }
        }
    }

    fn copy(&self) {
        let Some(document) = self.ready() else { return };
        self.ivars().busy.set(true);
        let export = self.start_export(document);
        self.set_copy_title("Copying…");
        run_in_background(move || {
            let picture = export.snapshot.picture();
            let data = picture.and_then(|frame| export::png_data(&frame, export.snapshot.scale));
            on_main(move |mtm| {
                let result = data
                    .and_then(export::copy_to_clipboard)
                    .map(|()| "Copied".to_string());
                let preview = export.origin.get(mtm).0.clone();
                preview.set_copy_title(if result.is_ok() { "Copied ✓" } else { "Copy" });
                export.finish(mtm, result, None);
                let preview = MainThreadBound::new(preview, mtm);
                later(Duration::from_millis(1500), move |mtm| {
                    preview.get(mtm).set_copy_title("Copy");
                });
            });
        });
    }

    /// Copies the text in an area of the picture, or in all that is kept of it. What was covered
    /// stays covered. Returns whether it has started.
    fn copy_text(&self, area: Option<PixelRect>) -> bool {
        let Some(document) = self.ready() else {
            return false;
        };
        self.ivars().busy.set(true);
        self.show_toast("Reading the text…");
        let mut snapshot = document.snapshot();
        if area.is_some() {
            snapshot.drawing.crop = area;
        }
        let state = Arc::new(MainThreadBound::new((self.retain(), document), self.mtm()));
        let waiting = Arc::downgrade(&state);
        later(Duration::from_secs(4), move |mtm| {
            let Some(state) = waiting.upgrade() else {
                return;
            };
            let (this, _) = state.get(mtm);
            if this.ivars().busy.get() {
                this.show_toast(
                    "Reading the text… The first time, macOS needs a minute or two to get ready.",
                );
            }
        });
        run_in_background(move || {
            let text = snapshot.picture().and_then(|picture| text::read(&picture));
            on_main(move |mtm| {
                let (this, document) = state.get(mtm);
                document.picture.clear_area();
                this.ivars().busy.set(false);
                this.text_ready(text);
            });
        });
        true
    }

    fn text_ready(&self, text: Result<String, String>) {
        if self.ivars().closed.get() {
            // Nobody waits for it any more, and the clipboard may have something else by now.
            return;
        }
        let copied = text.and_then(|text| {
            if !text.is_empty() {
                export::copy_text(&text)?;
            }
            Ok(text)
        });
        match copied {
            Ok(text) => {
                self.show_toast(
                    &match text.lines().filter(|line| !line.is_empty()).count() {
                        0 => "No text found".to_string(),
                        1 if text.chars().count() <= 40 => format!("Copied “{text}”"),
                        1 => "Copied 1 line".to_string(),
                        count => format!("Copied {} lines", look::thousands(count)),
                    },
                );
                self.hide_toast_later();
            }
            Err(message) => {
                self.hide_toast();
                show_error(self.mtm(), "The text could not be read", &message);
            }
        }
    }

    /// Shows a message at the bottom of the picture, in place of the last one.
    fn show_toast(&self, text: &str) {
        let (mtm, place) = (self.mtm(), &self.ivars().place);
        let label = look::label(mtm, text, 13.0, look::semibold(), &NSColor::whiteColor());
        let (space, inside) = (place.bounds().size, label.frame().size);
        let size = CGSize::new(inside.width + 32.0, inside.height + 18.0);
        let toast = Card::new(mtm, size, &look::color(look::INK, 0.94), size.height / 2.0);
        toast.add(&label, 16.0, 9.0);
        // Above the colours.
        let x = place.frame().origin.x + (space.width - size.width) / 2.0;
        toast.setFrameOrigin(CGPoint::new(x, 76.0));
        toast.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMaxXMargin,
        );
        self.hide_toast();
        if let Some(content) = self.ivars().window.contentView() {
            content.addSubview(&toast);
        }
        self.ivars().toast.replace(Some(toast));
    }

    fn hide_toast(&self) {
        if let Some(toast) = self.ivars().toast.take() {
            toast.removeFromSuperview();
        }
    }

    /// Hides the message in a moment, unless there is another one by then.
    fn hide_toast_later(&self) {
        let toast = self.ivars().toast.borrow().clone();
        let state = MainThreadBound::new((self.retain(), toast), self.mtm());
        later(Duration::from_secs(2), move |mtm| {
            let (this, toast) = state.get(mtm);
            let now = this
                .ivars()
                .toast
                .borrow()
                .as_deref()
                .map(std::ptr::from_ref);
            let same = now == toast.as_deref().map(std::ptr::from_ref);
            if same {
                this.hide_toast();
            }
        });
    }

    fn save(&self, format: Format) {
        if self.ivars().busy.get() {
            return;
        }
        // Decided now: a new capture can be on top when the dialog is done.
        let Some(document) = self.ready() else { return };
        self.ivars().busy.set(true);
        let panel = NSSavePanel::savePanel(self.mtm());
        // A file stays as it is; what is drawn on it is saved as a copy next to it.
        let original = self.file_of(document.id);
        let name = format!(
            "{}.{}",
            edited_name(original.as_deref()),
            format.extension()
        );
        if let Some(folder) = original.as_ref().and_then(|path| path.parent()) {
            panel.setDirectoryURL(NSURL::from_directory_path(folder).as_deref());
        }
        panel.setNameFieldStringValue(&NSString::from_str(&name));
        let extension = NSString::from_str(format.extension());
        if let Some(kind) = UTType::typeWithFilenameExtension(&extension) {
            panel.setAllowedContentTypes(&NSArray::from_retained_slice(&[kind]));
        }
        let this = self.retain();
        let chosen = panel.clone();
        let handler = RcBlock::new(move |response: NSModalResponse| {
            let path = chosen
                .URL()
                .filter(|_| response == NSModalResponseOK)
                .and_then(|url| url.path());
            let Some(path) = path.map(|p| p.to_string()) else {
                return this.finished(Ok(String::new()));
            };
            this.set_status("Saving…");
            let export = this.start_export(document.clone());
            run_in_background(move || {
                let path = PathBuf::from(path);
                let (picture, scale) = (export.snapshot.picture(), export.snapshot.scale);
                let saved = picture.and_then(|frame| export::save(&frame, scale, format, &path));
                let result = saved.map(|()| format!("Saved “{}”", export::file_name(&path)));
                on_main(move |mtm| export.finish(mtm, result, Some((path, format))));
            });
        });
        panel.beginSheetModalForWindow_completionHandler(&self.ivars().window, &handler);
    }
}

/// Name without extension for a changed copy of `original`, or for a new capture.
fn edited_name(original: Option<&Path>) -> String {
    let stem = original.and_then(|path| path.file_stem());
    stem.map_or_else(export::default_name, |stem| {
        format!("{} edited", stem.to_string_lossy())
    })
}

/// Adds and removes files, and keeps everything that is not in a file. What stays keeps its id, so the
/// stack does not jump.
fn merge(mut old: Vec<Item>, found: Vec<Saved>, mut new_id: impl FnMut() -> usize) -> Vec<Item> {
    let mut files = Vec::new();
    for saved in found {
        let same = |item: &Item| item.file.as_ref().is_some_and(|f| f.path == saved.path);
        let known = old.iter().position(same);
        let mut item = known.map_or_else(|| Item::new(new_id()), |index| old.remove(index));
        if item.file.as_ref() != Some(&saved) {
            item.passed = false;
        }
        item.file = Some(saved);
        files.push(item);
    }
    // The others were never saved, or their files are gone. What was drawn on those stays.
    let drawn = |item: &Item| item.document.as_ref().is_some_and(|d| d.is_needed());
    old.retain(|item| item.file.is_none() || drawn(item));
    old.iter_mut().for_each(|item| item.file = None);
    old.extend(files);
    old
}

/// An export in progress, with the drawing as it was when it started.
struct Export {
    snapshot: Snapshot,
    origin: MainThreadBound<(Retained<Preview>, Rc<Document>)>,
    work: Work,
}

impl Export {
    fn finish(
        self,
        mtm: MainThreadMarker,
        result: Result<String, String>,
        saved: Option<(PathBuf, Format)>,
    ) {
        let (preview, document) = self.origin.get(mtm);
        let ok = result.is_ok();
        if ok {
            document.exported.set(Some(self.snapshot.drawing.id));
        }
        preview.finished(result);
        if let Some((path, Format::Png)) = saved.filter(|_| ok) {
            preview.was_saved(document, &path, &self.snapshot.drawing);
        }
        // Last, because the app may quit here.
        self.work.finish(mtm, ok);
    }
}

/// Asks before drawings are lost.
fn confirm_discard(mtm: MainThreadMarker, action: &str) -> bool {
    confirm(
        mtm,
        "Your changes are not saved",
        "Copy or save the picture to keep them.",
        &format!("{action} Anyway"),
    )
}

/// Asks before captures are lost that were neither copied nor saved.
fn confirm_unsaved(mtm: MainThreadMarker, count: usize, action: &str) -> bool {
    let title = match count {
        1 => "This capture is not saved".to_string(),
        _ => format!("{count} captures are not saved"),
    };
    let text = "Copy or save what you want to keep.";
    confirm(mtm, &title, text, &format!("{action} Anyway"))
}

/// Whether the app may quit. Asks if that would lose something.
pub fn may_quit() -> bool {
    let open = OPEN.with_borrow(Clone::clone);
    open.is_none_or(|preview| preview.may_lose("Quit"))
}

const NOTHING: &str = "Your captures appear here when you have saved some.";

fn set_up_item(item: &NSToolbarItem, label: &str, tip: &str, image: &str) {
    item.setLabel(&NSString::from_str(label));
    item.setToolTip(Some(&NSString::from_str(tip)));
    item.setImage(Some(&symbol(image, label)));
    item.setBordered(true);
}

/// The choices that float over the picture while drawing.
fn style_card(
    mtm: MainThreadMarker,
    colors: &NSSegmentedControl,
    widths: &NSSegmentedControl,
) -> Retained<Card> {
    let (a, b) = (colors.frame().size, widths.frame().size);
    let size = CGSize::new(a.width + b.width + 36.0, a.height + 20.0);
    let card = Card::new(mtm, size, &look::color(look::INK, 0.94), size.height / 2.0);
    card.setAppearance(look::dark().as_deref());
    card.add(colors, 14.0, 10.0);
    card.add(widths, a.width + 22.0, 10.0);
    card.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMaxXMargin,
    );
    card
}

/// A row of choices of which one is selected, such as the tools. The tag tells the rows apart.
fn choices(
    mtm: MainThreadMarker,
    row: Row,
    images: &[Retained<NSImage>],
    names: &[String],
) -> Retained<NSSegmentedControl> {
    // SAFETY: the target and the action are set later.
    let control = unsafe {
        NSSegmentedControl::segmentedControlWithImages_trackingMode_target_action(
            &NSArray::from_retained_slice(images),
            NSSegmentSwitchTracking::SelectOne,
            None,
            None,
            mtm,
        )
    };
    control.setTag(row as isize);
    for (i, name) in names.iter().enumerate() {
        control.setToolTip_forSegment(Some(&NSString::from_str(name)), i as isize);
    }
    control.setSelectedSegment(0);
    control
}

fn swatch(&(name, color): &(&str, Color)) -> Retained<NSImage> {
    let palette = NSArray::from_retained_slice(&[look::color(color, 1.0)]);
    circle(
        name,
        &NSImageSymbolConfiguration::configurationWithPaletteColors(&palette),
    )
}

/// A dot that grows with the line width.
fn dot(&(name, width): &(&str, f64)) -> Retained<NSImage> {
    circle(
        name,
        &NSImageSymbolConfiguration::configurationWithPointSize_weight(
            3.0 + width * 1.5,
            look::regular(),
        ),
    )
}

fn circle(name: &str, configuration: &NSImageSymbolConfiguration) -> Retained<NSImage> {
    let image = symbol("circle.fill", name);
    image
        .imageWithSymbolConfiguration(configuration)
        .unwrap_or(image)
}

//! The window for captures: the stack of all of them at the left, the chosen one next to it, and a
//! toolbar with the drawing tools, Save and Copy.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::MainThreadBound;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSAppearanceCustomization,
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBezelStyle, NSButton, NSColor, NSImage,
    NSImageSymbolConfiguration, NSMenu, NSMenuItem, NSMenuToolbarItem, NSModalResponse,
    NSModalResponseOK, NSSavePanel, NSScreen, NSSegmentSwitchTracking, NSSegmentedControl, NSText,
    NSTextField, NSToolbar, NSToolbarDelegate, NSToolbarDisplayMode,
    NSToolbarFlexibleSpaceItemIdentifier, NSToolbarItem, NSToolbarItemVisibilityPriorityHigh,
    NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask, NSWindowToolbarStyle, NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSArray, NSNotification, NSObject, NSObjectProtocol, NSSet, NSString, NSURL, ns_string,
};
use objc2_uniform_type_identifiers::UTType;

use crate::capture::Shot;
use crate::document::{self, Document};
use crate::drawing::PictureView;
use crate::export::{self, Format};
use crate::library::{self, Saved};
use crate::look::{self, Card, Color, symbol};
use crate::marks::{self, Mark, Style, TOOL_KEYS, Tool};
use crate::permissions::{activate, confirm, show_error};
use crate::settings::Settings;
use crate::stack::{Entry, STACK_WIDTH, StackView, THUMBNAIL};
use crate::stitch::Frame;
use crate::threads::{Work, later, on_main, run_in_background};
use crate::thumbnail::Thumbnail;
use crate::viewer::MAP_WIDTH;

const MIN_SIZE: CGSize = CGSize::new(900.0, 460.0);

/// The first choice puts the tools away. In the order of `TOOL_KEYS`.
const TOOLS: [(&str, &str, Option<Tool>); 6] = [
    ("cursorarrow", "Select and move", None),
    ("arrow.up.right", "Arrow", Some(Tool::Arrow)),
    ("rectangle", "Rectangle", Some(Tool::Rectangle)),
    ("scribble", "Pen", Some(Tool::Pen)),
    ("textformat", "Text", Some(Tool::Text)),
    ("rectangle.fill", "Hide", Some(Tool::Hide)),
];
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
    /// Files are only read when they are chosen, and let go afterwards unless something was drawn.
    document: Option<Rc<Document>>,
}

struct PreviewIvars {
    window: Retained<NSWindow>,
    stack: Retained<StackView>,
    /// From the top of the stack down: first what is not saved, then files, newest first.
    items: RefCell<Vec<Item>>,
    next_id: Cell<usize>,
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
    color: Cell<Color>,
    width: Cell<f64>,
    /// An export is running or its dialog is open.
    busy: Cell<bool>,
    /// Tells the threads that load small pictures to stop.
    closed: Arc<AtomicBool>,
    loading: Cell<bool>,
    /// Files next to the selected one, read before they are needed.
    ahead: RefCell<Vec<(usize, Shot)>>,
    /// Items that are being read.
    reading: RefCell<HashSet<usize>>,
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
            self.ivars().closed.store(true, Ordering::Relaxed);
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
            let index = TOOL_KEYS.find(&key.to_string().to_lowercase()).unwrap_or(0);
            if index < TOOLS.len() {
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

        #[unsafe(method(showInFinder:))]
        fn show_in_finder(&self, _: Option<&AnyObject>) {
            if let Some(file) = self.selected_file() {
                let url = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
                let urls = NSArray::from_retained_slice(&[url]);
                NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&urls);
            }
        }

        #[unsafe(method(removeCapture:))]
        fn remove_capture(&self, _: Option<&AnyObject>) {
            // While typing, Cmd+Delete is for the text, and with a mark selected it is for that.
            let first = self.ivars().window.firstResponder();
            if let Some(text) = first.and_then(|first| first.downcast::<NSText>().ok()) {
                // SAFETY: a standard action, with no sender.
                unsafe { text.tryToPerform_with(sel!(deleteToBeginningOfLine:), None) };
            } else if !self.picture().is_some_and(|picture| picture.remove_selection()) {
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
            let picture = self.picture();
            let style = picture.as_ref().and_then(|p| p.style());
            ivars.styles.setHidden(style.is_none());
            if picture.is_some_and(|p| p.has_tool() && p.has_selection()) {
                self.set_status("press V to move or change what you drew");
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
            + if picture.height > height * 1.8 {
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
        let names = TOOLS.map(|(_, name, _)| name);
        let tools = choices(
            mtm,
            Row::Tool,
            &TOOLS.map(|(image, name, _)| symbol(image, name)),
            &std::array::from_fn::<_, 6, _>(|i| {
                let key = TOOL_KEYS[i..i + 1].to_uppercase();
                format!("{} ({key})", names[i])
            }),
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
            color: Cell::new(color),
            width: Cell::new(width),
            busy: Cell::new(false),
            closed: Arc::default(),
            loading: Cell::new(false),
            ahead: RefCell::default(),
            reading: RefCell::default(),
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

    fn document(&self, shot: Shot) -> Rc<Document> {
        let space = self.ivars().place.bounds().size;
        Document::new(self.mtm(), shot, space, self.style(), self)
    }

    fn new_id(&self) -> usize {
        self.ivars().next_id.replace(self.ivars().next_id.get() + 1)
    }

    /// Puts a new capture on top of the stack.
    fn add(&self, shot: Shot) {
        let id = self.new_id();
        let (small_width, small_height) = THUMBNAIL;
        let frame = &shot.frame;
        let mut small = Thumbnail::new(frame.width, small_width);
        // Only the top of it is visible on a card.
        let rows = (frame.width * small_height / small_width + 1).min(frame.height);
        small.update(&frame.data[..rows * frame.width * 4], 0);
        let item = Item {
            id,
            file: None,
            document: Some(self.document(shot)),
        };
        self.ivars().items.borrow_mut().insert(0, item);
        self.update_stack();
        self.ivars().stack.set_picture(id, Arc::new(small.frame()));
        self.ivars().stack.select(Some(id));
        self.show_selected();
        self.refresh();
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
        let folders = library::folders(vec![Settings::load().folder]);
        let this = MainThreadBound::new(self.retain(), self.mtm());
        run_in_background(move || {
            let found = library::find(&folders);
            on_main(move |mtm| this.get(mtm).update_files(found));
        });
    }

    fn update_files(&self, found: Vec<Saved>) {
        let ivars = self.ivars();
        if ivars.closed.load(Ordering::Relaxed) {
            return;
        }
        let old = ivars.items.take();
        let items = merge(old, found, || self.new_id());
        ivars.items.replace(items);
        self.update_stack();
        self.load_pictures();
        let selected = ivars.stack.selected();
        let still_there = ivars.items.borrow().iter().any(|i| Some(i.id) == selected);
        if !still_there {
            let first = ivars.items.borrow().first().map(|item| item.id);
            ivars.stack.select(first);
            self.show_selected();
        }
    }

    /// Loads the small pictures of files, one after the other, from the top of the stack down.
    fn load_pictures(&self) {
        let ivars = self.ivars();
        let missing = |item: &Item| {
            let file = item.file.as_ref()?;
            (!ivars.stack.has_picture(item.id)).then(|| (item.id, file.path.clone()))
        };
        let missing: Vec<_> = ivars.items.borrow().iter().filter_map(missing).collect();
        if missing.is_empty() || ivars.loading.replace(true) {
            return;
        }
        let closed = ivars.closed.clone();
        let this = Arc::new(MainThreadBound::new(self.retain(), self.mtm()));
        run_in_background(move || {
            for (id, path) in missing {
                if closed.load(Ordering::Relaxed) {
                    break;
                }
                let picture = objc2::rc::autoreleasepool(|_| {
                    library::thumbnail(&path, THUMBNAIL.0, THUMBNAIL.1)
                });
                // An unreadable file gets an empty card, or it would be tried again and again.
                let picture = Arc::new(picture.unwrap_or(Frame {
                    width: 1,
                    height: 0,
                    data: Vec::new(),
                }));
                let this = this.clone();
                on_main(move |mtm| this.get(mtm).ivars().stack.set_picture(id, picture));
            }
            on_main(move |mtm| {
                let this = this.get(mtm);
                this.ivars().loading.set(false);
                // Files that were found in the meantime.
                this.load_pictures();
            });
        });
    }

    fn selected_file(&self) -> Option<PathBuf> {
        self.file_of(self.ivars().stack.selected()?)
    }

    fn file_of(&self, id: usize) -> Option<PathBuf> {
        let items = self.ivars().items.borrow();
        let item = items.iter().find(|item| item.id == id)?;
        item.file.as_ref().map(|file| file.path.clone())
    }

    /// Shows the capture that is selected in the stack, and reads it first if necessary.
    fn show_selected(&self) {
        let ivars = self.ivars();
        let selected = ivars.stack.selected();
        let near = self.near_selected();
        // Let go of files that were only looked at, except those next to this one.
        for item in ivars.items.borrow_mut().iter_mut() {
            let done = item.file.is_some() && Some(item.id) != selected && !near.contains(&item.id);
            let drawn = |d: &Rc<Document>| d.has_unsaved_marks();
            if done && !item.document.as_ref().is_some_and(drawn) {
                item.document = None;
            }
        }
        ivars
            .ahead
            .borrow_mut()
            .retain(|(id, _)| near.contains(id) || Some(*id) == selected);

        let document = {
            let items = ivars.items.borrow();
            let item = items.iter().find(|item| Some(item.id) == selected);
            item.and_then(|item| item.document.clone())
        };
        let ready = {
            let mut ahead = ivars.ahead.borrow_mut();
            let index = ahead.iter().position(|(id, _)| Some(*id) == selected);
            index.map(|index| ahead.swap_remove(index))
        };
        match (document, ready, selected) {
            (Some(document), ..) => self.show_document(Some(document)),
            (None, Some((id, shot)), _) => self.opened(id, Ok(shot)),
            (None, None, Some(id)) if self.file_of(id).is_some() => self.read(id),
            _ => self.show_document(None),
        }
        // The next one is probably above or below, so have it ready.
        for id in near {
            self.read_ahead(id);
        }
    }

    /// The cards above and below the selected one.
    fn near_selected(&self) -> Vec<usize> {
        let items = self.ivars().items.borrow();
        let selected = self.ivars().stack.selected();
        let Some(index) = items.iter().position(|item| Some(item.id) == selected) else {
            return Vec::new();
        };
        let near = [index.checked_add(1), index.checked_sub(1)];
        let near = near.into_iter().flatten().filter_map(|i| items.get(i));
        near.map(|item| item.id).collect()
    }

    fn read_ahead(&self, id: usize) {
        /// Bytes of a file. Larger ones would take a lot of memory just in case.
        const LIMIT: u64 = 25_000_000;
        let ivars = self.ivars();
        let open = |item: &Item| item.id == id && item.document.is_some();
        let known = ivars.items.borrow().iter().any(open)
            || ivars.ahead.borrow().iter().any(|(ready, _)| *ready == id);
        let size = self.file_of(id).and_then(|path| path.metadata().ok());
        if !known && size.is_some_and(|data| data.len() <= LIMIT) {
            self.read(id);
        }
    }

    /// Reads a file on a worker thread, and shows it if it is still the selected one then.
    fn read(&self, id: usize) {
        let Some(path) = self.file_of(id) else { return };
        if !self.ivars().reading.borrow_mut().insert(id) {
            return;
        }
        let this = MainThreadBound::new(self.retain(), self.mtm());
        run_in_background(move || {
            let shot = library::open(&path);
            on_main(move |mtm| {
                let this = this.get(mtm);
                let ivars = this.ivars();
                ivars.reading.borrow_mut().remove(&id);
                if ivars.closed.load(Ordering::Relaxed) {
                    return;
                }
                if ivars.stack.selected() == Some(id) {
                    this.opened(id, shot);
                } else if let (Ok(shot), true) = (shot, this.near_selected().contains(&id)) {
                    ivars.ahead.borrow_mut().push((id, shot));
                }
            });
        });
    }

    fn opened(&self, id: usize, shot: Result<Shot, String>) {
        let ivars = self.ivars();
        let document = match shot {
            Ok(shot) => self.document(shot),
            Err(message) => {
                self.show_document(None);
                return ivars.window.setSubtitle(&NSString::from_str(&message));
            }
        };
        document.kept.set(true);
        if let Some(item) = ivars
            .items
            .borrow_mut()
            .iter_mut()
            .find(|item| item.id == id)
        {
            item.document = Some(document.clone());
        }
        self.show_document(Some(document));
    }

    /// Puts `new` in place of `old`, with a short fade between them.
    fn fade_to(&self, new: &NSView, old: Option<&NSView>) {
        const TIME: f64 = 0.16;
        let place = &self.ivars().place;
        // What is left of an earlier fade, when the user is quick.
        for view in place.subviews().iter() {
            if !std::ptr::eq(&*view, new) && !old.is_some_and(|old| std::ptr::eq(&*view, old)) {
                view.removeFromSuperview();
            }
        }
        let calm = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        let Some(old) = old.filter(|old| !calm && !std::ptr::eq(*old, new)) else {
            new.setAlphaValue(1.0);
            place.addSubview(new);
            return old
                .filter(|old| !std::ptr::eq(*old, new))
                .into_iter()
                .for_each(|old| {
                    old.removeFromSuperview();
                });
        };
        old.setAlphaValue(1.0);
        new.setAlphaValue(0.0);
        // Above the old one, which stays visible until it is covered.
        place.addSubview(new);
        let view = new.retain();
        let changes = RcBlock::new(move |context: NonNull<NSAnimationContext>| {
            // SAFETY: the context is valid during the call.
            unsafe { context.as_ref() }.setDuration(TIME);
            view.animator().setAlphaValue(1.0);
        });
        let (this, old) = (self.retain(), old.retain());
        let done = RcBlock::new(move || {
            let current = this.ivars().current.borrow();
            // Unless the user has gone back to it.
            if !current.as_ref().is_some_and(|current| current.view == old) {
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
        ivars.empty.setHidden(document.is_some());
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
        let tool = ivars.tools.selectedSegment().max(0) as usize;
        document.picture.set_tool(TOOLS[tool].2);
        self.set_status(document.remark);
        self.update_toolbar();
        // Keep the keyboard in the stack while the user goes through it.
        let first = ivars.window.firstResponder();
        let in_stack = first.is_some_and(|f| f.isKindOfClass(StackView::class()));
        if !in_stack {
            ivars.window.makeFirstResponder(Some(&document.picture));
        }
    }

    /// Moves the selected file to the Trash, or drops a capture that is not saved.
    fn remove_selected(&self) {
        let ivars = self.ivars();
        let Some(id) = ivars.stack.selected() else {
            return;
        };
        let file = self.selected_file();
        let current = ivars.current.borrow().clone();
        let drawn = current.as_ref().is_some_and(|d| d.has_unsaved_marks());
        let lost = file.is_none() && current.is_some_and(|d| !d.kept.get());
        if drawn && !confirm_discard(self.mtm(), "Delete") {
            return;
        }
        if lost && !drawn && !confirm_unsaved(self.mtm(), 1, "Discard") {
            return;
        }
        if let Some(Err(message)) = file.map(|path| library::move_to_trash(&path)) {
            return show_error(self.mtm(), "It could not be moved to the Trash", &message);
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
        self.show_selected();
    }

    /// Whether closing or quitting is fine. Asks if work would be lost.
    fn may_lose(&self, action: &str) -> bool {
        let documents: Vec<(Rc<Document>, bool)> = {
            let items = self.ivars().items.borrow();
            let open = items
                .iter()
                .filter_map(|i| Some((i.document.clone()?, i.file.is_none())));
            open.collect()
        };
        if documents.iter().any(|(d, _)| d.has_unsaved_marks()) {
            return confirm_discard(self.mtm(), action);
        }
        // Closing the only capture is how to say no to it. Several may have been forgotten.
        let unsaved = documents
            .iter()
            .filter(|(d, new)| *new && !d.kept.get())
            .count();
        unsaved < 2 || confirm_unsaved(self.mtm(), unsaved, action)
    }

    fn choose_tool(&self, index: usize) {
        self.ivars().tools.setSelectedSegment(index as isize);
        if let Some(picture) = self.picture() {
            picture.set_tool(TOOLS[index].2);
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
                    // SAFETY: this object implements the actions and outlives the menu.
                    let entry = unsafe {
                        NSMenuItem::initWithTitle_action_keyEquivalent(
                            NSMenuItem::alloc(mtm),
                            &NSString::from_str(title),
                            Some(action),
                            ns_string!(""),
                        )
                    };
                    // SAFETY: as above.
                    unsafe { entry.setTarget(Some(self)) };
                    menu.addItem(&entry);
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
    fn start_export(&self) -> Option<Export> {
        let id = self.ivars().stack.selected()?;
        let document = self.ivars().current.borrow().clone()?;
        let (marks, version) = document.picture.marks();
        Some(Export {
            frame: document.frame.clone(),
            scale: document.scale,
            marks,
            version,
            id,
            origin: MainThreadBound::new((self.retain(), document), self.mtm()),
            work: Work::start(),
        })
    }

    /// Shows the size of the picture and what just happened, under the title.
    fn set_status(&self, text: &str) {
        let ivars = self.ivars();
        let Some(size) = ivars.current.borrow().as_ref().map(|d| d.size.clone()) else {
            return;
        };
        let subtitle = match text {
            "" => size,
            _ => format!("{size} · {text}"),
        };
        ivars.window.setSubtitle(&NSString::from_str(&subtitle));
    }

    /// A capture is in a PNG file now.
    fn was_saved(&self, id: usize, path: PathBuf, hides: bool) {
        library::remember_folder(&path);
        let original = {
            let mut items = self.ivars().items.borrow_mut();
            let item = items.iter_mut().find(|item| item.id == id);
            item.and_then(|item| match &item.file {
                Some(file) => Some(file.path.clone()),
                None => {
                    item.file = Saved::new(path.clone());
                    None
                }
            })
        };
        // Saved over itself, so the card shows an old picture.
        if original.as_ref() == Some(&path) {
            self.ivars().stack.forget_picture(id);
            self.ivars()
                .ahead
                .borrow_mut()
                .retain(|(ready, _)| *ready != id);
        }
        self.update_stack();
        self.refresh();
        let Some(original) = original.filter(|original| hides && *original != path) else {
            return;
        };
        let question = format!(
            "“{}” is unchanged. Only the copy you just saved hides it.",
            export::file_name(&original)
        );
        let title = "The original still shows what you covered";
        if confirm(self.mtm(), title, &question, "Move Original to Trash") {
            match library::move_to_trash(&original) {
                Ok(()) => self.refresh(),
                Err(message) => {
                    show_error(self.mtm(), "It could not be moved to the Trash", &message);
                }
            }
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
        if self.ivars().busy.replace(true) {
            return;
        }
        let Some(export) = self.start_export() else {
            return self.ivars().busy.set(false);
        };
        self.set_copy_title("Copying…");
        run_in_background(move || {
            let data = export
                .picture()
                .and_then(|frame| export::png_data(&frame, export.scale));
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

    fn save(&self, format: Format) {
        if self.ivars().current.borrow().is_none() || self.ivars().busy.replace(true) {
            return;
        }
        let panel = NSSavePanel::savePanel(self.mtm());
        // A file stays as it is; what is drawn on it is saved as a copy next to it.
        let original = self.selected_file();
        let stem = original.as_ref().and_then(|path| path.file_stem());
        let name = stem.map_or_else(export::default_name, |stem| {
            format!("{} edited", stem.to_string_lossy())
        });
        let name = format!("{name}.{}", format.extension());
        if let Some(folder) = original.as_ref().and_then(|path| path.parent()) {
            let folder = NSString::from_str(&folder.to_string_lossy());
            panel.setDirectoryURL(Some(&NSURL::fileURLWithPath(&folder)));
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
            let Some(export) = this.start_export() else {
                return this.finished(Ok(String::new()));
            };
            run_in_background(move || {
                let path = PathBuf::from(path);
                let saved = export
                    .picture()
                    .and_then(|frame| export::save(&frame, export.scale, format, &path));
                let result = saved.map(|()| format!("Saved “{}”", export::file_name(&path)));
                on_main(move |mtm| export.finish(mtm, result, Some((path, format))));
            });
        });
        panel.beginSheetModalForWindow_completionHandler(&self.ivars().window, &handler);
    }
}

/// Adds and removes files, and keeps everything that is not in a file. What stays keeps its id, so the
/// stack does not jump.
fn merge(old: Vec<Item>, found: Vec<Saved>, mut new_id: impl FnMut() -> usize) -> Vec<Item> {
    let (mut items, mut files) = (Vec::new(), Vec::new());
    for mut item in old {
        let gone = item
            .file
            .as_ref()
            .is_some_and(|file| !found.iter().any(|f| f.path == file.path));
        if gone
            && item
                .document
                .as_ref()
                .is_some_and(|d| d.has_unsaved_marks())
        {
            // Deleted elsewhere while it was drawn on.
            item.file = None;
        } else if gone {
            continue;
        }
        if item.file.is_none() {
            items.push(item);
        } else {
            files.push(item);
        }
    }
    for saved in found {
        let known = files
            .iter()
            .position(|i| i.file.as_ref().is_some_and(|f| f.path == saved.path));
        let mut item = known.map_or_else(
            || Item {
                id: new_id(),
                file: None,
                document: None,
            },
            |index| files.swap_remove(index),
        );
        item.file = Some(saved);
        items.push(item);
    }
    items
}

/// An export in progress, with the drawing as it was when it started.
struct Export {
    frame: Arc<Frame>,
    scale: f64,
    marks: Vec<Mark>,
    version: usize,
    /// Of the item in the stack.
    id: usize,
    origin: MainThreadBound<(Retained<Preview>, Rc<Document>)>,
    work: Work,
}

impl Export {
    /// The picture with the drawing on it.
    fn picture(&self) -> Result<Arc<Frame>, String> {
        marks::flatten(&self.frame, self.scale, &self.marks)
    }

    fn finish(
        self,
        mtm: MainThreadMarker,
        result: Result<String, String>,
        saved: Option<(PathBuf, Format)>,
    ) {
        let (preview, document) = self.origin.get(mtm);
        self.work.finish(mtm, result.is_ok());
        let ok = result.is_ok();
        if ok {
            document.exported.set(self.version);
            document.kept.set(true);
        }
        preview.finished(result);
        if let Some((path, Format::Png)) = saved.filter(|_| ok) {
            let hides = self.marks.iter().any(|mark| mark.tool == Tool::Hide);
            preview.was_saved(self.id, path, hides);
        }
    }
}

/// Asks before drawings are lost.
fn confirm_discard(mtm: MainThreadMarker, action: &str) -> bool {
    confirm(
        mtm,
        "Your drawings are not saved",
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

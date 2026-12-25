//! The preview window: a toolbar with the drawing tools, Save and Copy, and the picture.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use block2::RcBlock;
use dispatch2::MainThreadBound;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAppearanceCustomization, NSAutoresizingMaskOptions, NSBackingStoreType, NSBezelStyle,
    NSButton, NSColor, NSImage, NSImageSymbolConfiguration, NSMenu, NSMenuItem, NSMenuToolbarItem,
    NSModalResponse, NSModalResponseOK, NSSavePanel, NSScreen, NSSegmentSwitchTracking,
    NSSegmentedControl, NSToolbar, NSToolbarDelegate, NSToolbarDisplayMode,
    NSToolbarFlexibleSpaceItemIdentifier, NSToolbarItem, NSToolbarItemVisibilityPriorityHigh,
    NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask, NSWindowToolbarStyle,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSArray, NSNotification, NSObject, NSObjectProtocol, NSSet, NSString, ns_string,
};
use objc2_uniform_type_identifiers::UTType;

use crate::capture::Shot;
use crate::drawing::PictureView;
use crate::export::{self, Format};
use crate::look::{self, Card, Color, symbol};
use crate::marks::{self, Mark, Style, TOOL_KEYS, Tool};
use crate::permissions::{activate, confirm, show_error};
use crate::settings::Settings;
use crate::stitch::Frame;
use crate::threads::{Work, later, on_main, run_in_background};
use crate::viewer::{MAP_WIDTH, MapView, banner, scroll_view};

const MIN_SIZE: CGSize = CGSize::new(780.0, 420.0);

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
    /// Open previews. Main thread only, like everything in them.
    static OPEN: RefCell<Vec<Retained<Preview>>> = const { RefCell::new(Vec::new()) };
}

/// Shows a finished capture in a new window.
pub fn show(mtm: MainThreadMarker, shot: Shot) {
    let preview = Preview::new(mtm, shot);
    OPEN.with_borrow_mut(|open| open.push(preview.clone()));
    activate(mtm);
    let window = &preview.ivars().window;
    window.makeKeyAndOrderFront(None);
    window.orderFrontRegardless();
}

/// The windows of all open previews.
pub fn windows() -> Vec<Retained<NSWindow>> {
    OPEN.with_borrow(|open| open.iter().map(|p| p.ivars().window.clone()).collect())
}

struct PreviewIvars {
    frame: Arc<Frame>,
    scale: f64,
    window: Retained<NSWindow>,
    /// Size of the picture, for the subtitle.
    size: String,
    picture: Retained<PictureView>,
    tools: Retained<NSSegmentedControl>,
    colors: Retained<NSSegmentedControl>,
    widths: Retained<NSSegmentedControl>,
    /// Holds colours and widths. Only visible while they make a difference.
    styles: Retained<Card>,
    copy_button: Retained<NSButton>,
    color: Cell<Color>,
    width: Cell<f64>,
    /// Version of the drawing in the last export.
    exported: Cell<usize>,
    /// An export is running or its dialog is open.
    busy: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PreviewIvars]
    #[name = "JhotpotPreview"]
    /// Owns one preview window and handles its buttons.
    struct Preview;

    unsafe impl NSObjectProtocol for Preview {}

    // SAFETY: the signature matches the protocol.
    unsafe impl NSWindowDelegate for Preview {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _: &NSWindow) -> bool {
            !self.has_unsaved_marks() || confirm_discard(self.mtm(), "Close")
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _: &NSNotification) {
            let closed = OPEN.with_borrow_mut(|open| {
                let index = open.iter().position(|p| std::ptr::eq(&**p, self))?;
                Some(open.swap_remove(index))
            });
            // Released later, because this object must survive the call it is in.
            let closed = MainThreadBound::new(closed, self.mtm());
            on_main(move |_| drop(closed));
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
            } else if self.ivars().picture.deselect() {
                // Esc goes back step by step: selection, tool, window.
            } else if self.ivars().picture.has_tool() {
                self.choose_tool(0);
            } else {
                self.ivars().window.performClose(None);
            }
        }

        #[unsafe(method(validateToolbarItem:))]
        fn validate(&self, item: &NSToolbarItem) -> bool {
            let picture = &self.ivars().picture;
            match item.itemIdentifier().to_string().as_str() {
                "undo" => picture.can_undo(),
                "redo" => picture.can_redo(),
                _ => true,
            }
        }

        #[unsafe(method(closeBanner:))]
        fn close_banner(&self, button: &NSButton) {
            // SAFETY: called on the main thread; the views are retained while in use.
            let banner = unsafe { button.superview() };
            let (Some(banner), Some(content)) = (banner, self.ivars().window.contentView()) else {
                return;
            };
            // What ended below the strip now goes up to the toolbar.
            let bottom = banner.frame().min().y;
            banner.removeFromSuperview();
            for view in content.subviews().iter() {
                let mut frame = view.frame();
                if (frame.max().y - bottom).abs() < 1.0 {
                    frame.size.height = content.bounds().size.height - frame.origin.y;
                    view.setFrame(frame);
                }
            }
        }

        #[unsafe(method(undoMark:))]
        fn undo_mark(&self, _: Option<&AnyObject>) {
            self.ivars().picture.undo();
        }

        #[unsafe(method(redoMark:))]
        fn redo_mark(&self, _: Option<&AnyObject>) {
            self.ivars().picture.redo();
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
            ivars.picture.set_style(Style {
                color: ivars.color.get(),
                width: ivars.width.get(),
            });
        }

        /// The picture view calls this when marks or selection changed.
        #[unsafe(method(drawingChanged:))]
        fn drawing_changed(&self, _: Option<&AnyObject>) {
            let ivars = self.ivars();
            let style = ivars.picture.style();
            ivars.styles.setHidden(style.is_none());
            if ivars.picture.has_tool() && ivars.picture.has_selection() {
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
fn toolbar_items() -> [&'static NSString; 7] {
    // SAFETY: a constant string.
    let space = unsafe { NSToolbarFlexibleSpaceItemIdentifier };
    [
        space,
        ns_string!("tools"),
        space,
        ns_string!("undo"),
        ns_string!("redo"),
        ns_string!("save"),
        ns_string!("copy"),
    ]
}

impl Preview {
    fn new(mtm: MainThreadMarker, shot: Shot) -> Retained<Self> {
        let Shot {
            frame,
            scale,
            note,
            remark,
            map,
        } = shot;
        let picture_size = CGSize::new(frame.width as f64 / scale, frame.height as f64 / scale);
        let screen =
            NSScreen::mainScreen(mtm).map_or(CGSize::new(1280.0, 800.0), |s| s.visibleFrame().size);
        // Some air around small pictures; large ones get most of the screen.
        let fit = |picture: f64, min: f64, screen: f64| {
            (picture + 48.0).clamp(min, (screen * 0.85).max(min))
        };
        let height = fit(picture_size.height, MIN_SIZE.height, screen.height);
        // Only worth its space if there is a lot to scroll.
        let map = map.filter(|_| picture_size.height > height * 1.8);
        let map_width = if map.is_some() { MAP_WIDTH } else { 0.0 };
        let width = fit(picture_size.width + map_width, MIN_SIZE.width, screen.width);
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
        window.setTitle(ns_string!("Jhotpot"));
        window.setContentMinSize(MIN_SIZE);

        let (color, width) = (COLORS[0].1, WIDTHS[1].1);
        let picture = PictureView::new(mtm, frame.clone(), scale, Style { color, width });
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

        let this = Self::alloc(mtm).set_ivars(PreviewIvars {
            size: format!(
                "{} × {} px",
                look::thousands(frame.width),
                look::thousands(frame.height)
            ),
            frame,
            scale,
            window: window.clone(),
            picture: picture.clone(),
            tools: tools.clone(),
            colors: colors.clone(),
            widths: widths.clone(),
            styles: styles.clone(),
            copy_button: copy_button.clone(),
            color: Cell::new(color),
            width: Cell::new(width),
            exported: Cell::new(0),
            busy: Cell::new(false),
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
            let mut height = space.height;
            if let Some(note) = note {
                let banner = banner(mtm, &note, space.width, &this);
                height -= banner.frame().size.height;
                banner.setFrameOrigin(CGPoint::new(0.0, height));
                content.addSubview(&banner);
            }
            let area = CGSize::new(space.width - map_width, height);
            let scroll = scroll_view(mtm, &picture, CGRect::new(CGPoint::ZERO, area));
            content.addSubview(&scroll);
            if let Some(map) = map {
                let place = CGRect::new(
                    CGPoint::new(area.width, 0.0),
                    CGSize::new(map_width, height),
                );
                content.addSubview(&MapView::new(mtm, map, scroll, place));
            }
            let x = (area.width - styles.frame().size.width) / 2.0;
            styles.setFrameOrigin(CGPoint::new(x, 20.0));
            styles.setHidden(true);
            content.addSubview(&styles);
        }
        this.set_status(remark.unwrap_or_default());
        window.makeFirstResponder(Some(&picture));
        window.center();
        this
    }

    fn choose_tool(&self, index: usize) {
        let ivars = self.ivars();
        ivars.tools.setSelectedSegment(index as isize);
        ivars.picture.set_tool(TOOLS[index].2);
        ivars.window.makeFirstResponder(Some(&ivars.picture));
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

    fn has_unsaved_marks(&self) -> bool {
        let ivars = self.ivars();
        ivars.picture.has_unsaved_marks(ivars.exported.get())
    }

    /// What an export needs, ready to be sent to a worker thread.
    fn start_export(&self) -> Export {
        let ivars = self.ivars();
        let (marks, version) = ivars.picture.marks();
        Export {
            preview: MainThreadBound::new(self.retain(), self.mtm()),
            frame: ivars.frame.clone(),
            scale: ivars.scale,
            marks,
            version,
            work: Work::start(),
        }
    }

    /// Shows the size of the picture and what just happened, under the title.
    fn set_status(&self, text: &str) {
        let ivars = self.ivars();
        let subtitle = match text {
            "" => ivars.size.clone(),
            _ => format!("{} · {text}", ivars.size),
        };
        ivars.window.setSubtitle(&NSString::from_str(&subtitle));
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
        self.set_copy_title("Copying…");
        let export = self.start_export();
        run_in_background(move || {
            let data = export
                .picture()
                .and_then(|frame| export::png_data(&frame, export.scale));
            on_main(move |mtm| {
                let result = data
                    .and_then(export::copy_to_clipboard)
                    .map(|()| "Copied".to_string());
                let preview = export.preview.get(mtm).clone();
                preview.set_copy_title(if result.is_ok() { "Copied ✓" } else { "Copy" });
                export.finish(mtm, result);
                let preview = MainThreadBound::new(preview, mtm);
                later(Duration::from_millis(1500), move |mtm| {
                    preview.get(mtm).set_copy_title("Copy");
                });
            });
        });
    }

    fn save(&self, format: Format) {
        if self.ivars().busy.replace(true) {
            return;
        }
        let panel = NSSavePanel::savePanel(self.mtm());
        let name = format!("{}.{}", export::default_name(), format.extension());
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
            let export = this.start_export();
            run_in_background(move || {
                let path = Path::new(&path);
                let saved = export
                    .picture()
                    .and_then(|frame| export::save(&frame, export.scale, format, path));
                let result = saved.map(|()| format!("Saved “{}”", export::file_name(path)));
                on_main(move |mtm| export.finish(mtm, result));
            });
        });
        panel.beginSheetModalForWindow_completionHandler(&self.ivars().window, &handler);
    }
}

/// An export in progress, with the drawing as it was when it started.
struct Export {
    preview: MainThreadBound<Retained<Preview>>,
    frame: Arc<Frame>,
    scale: f64,
    marks: Vec<Mark>,
    version: usize,
    work: Work,
}

impl Export {
    /// The picture with the drawing on it.
    fn picture(&self) -> Result<Arc<Frame>, String> {
        marks::flatten(&self.frame, self.scale, &self.marks)
    }

    fn finish(self, mtm: MainThreadMarker, result: Result<String, String>) {
        let preview = self.preview.get(mtm);
        self.work.finish(mtm, result.is_ok());
        if result.is_ok() {
            preview.ivars().exported.set(self.version);
        }
        preview.finished(result);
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

/// Whether the app may quit. Asks if that would lose drawings.
pub fn may_quit(mtm: MainThreadMarker) -> bool {
    let previews = OPEN.with_borrow(Vec::clone);
    !previews.iter().any(|p| p.has_unsaved_marks()) || confirm_discard(mtm, "Quit")
}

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

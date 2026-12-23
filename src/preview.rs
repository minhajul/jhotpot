//! The preview window: the picture, drawing tools above it, and Copy, Save and Close below it.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::Arc;

use block2::RcBlock;
use dispatch2::MainThreadBound;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSButton, NSColor, NSEventModifierFlags,
    NSFontWeightRegular, NSImage, NSImageSymbolConfiguration, NSLineBreakMode, NSModalResponse,
    NSModalResponseOK, NSPasteboard, NSPasteboardTypePNG, NSSavePanel, NSScreen, NSScrollView,
    NSSegmentSwitchTracking, NSSegmentedControl, NSTextField, NSView, NSWindow, NSWindowDelegate,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSArray, NSData, NSDate, NSDateFormatter, NSLocale, NSNotification, NSObject, NSObjectProtocol,
    NSString, ns_string,
};
use objc2_uniform_type_identifiers::UTType;

use crate::capture::Shot;
use crate::drawing::{self, Color, Mark, PictureView, Style, Tool};
use crate::export::{self, Format};
use crate::permissions::{activate, confirm, show_error};
use crate::stitch::Frame;
use crate::threads::{on_main, run_in_background};

const BAR_HEIGHT: f64 = 52.0;
const TOOLBAR_HEIGHT: f64 = 44.0;
const MIN_WIDTH: f64 = 700.0;
const BUTTON: CGSize = CGSize::new(96.0, 32.0);

/// The first choice puts the tools away.
const TOOLS: [(&str, &str, Option<Tool>); 6] = [
    ("cursorarrow", "No tool", None),
    ("arrow.up.right", "Arrow", Some(Tool::Arrow)),
    ("rectangle", "Rectangle", Some(Tool::Rectangle)),
    ("scribble", "Pen", Some(Tool::Pen)),
    ("textformat", "Text", Some(Tool::Text)),
    ("rectangle.fill", "Hide with a black box", Some(Tool::Hide)),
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

/// Takes the previews off screen while something else is captured, or brings those back.
pub fn set_all_hidden(hidden: bool) {
    for preview in OPEN.with_borrow(Vec::clone) {
        preview.set_hidden(hidden);
    }
}

struct PreviewIvars {
    frame: Arc<Frame>,
    scale: f64,
    window: Retained<NSWindow>,
    status: Retained<NSTextField>,
    picture: Retained<PictureView>,
    color: Cell<Color>,
    width: Cell<f64>,
    /// Revision of the drawing in the last export.
    exported: Cell<usize>,
    /// An export is running or its dialog is open.
    busy: Cell<bool>,
    /// Taken off screen for a capture.
    hidden: Cell<bool>,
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

    // Button actions, all with the standard signature.
    impl Preview {
        #[unsafe(method(copyImage:))]
        fn copy_image(&self, _: Option<&AnyObject>) {
            self.copy();
        }

        #[unsafe(method(savePng:))]
        fn save_png(&self, _: Option<&AnyObject>) {
            self.save(Format::Png);
        }

        #[unsafe(method(savePdf:))]
        fn save_pdf(&self, _: Option<&AnyObject>) {
            self.save(Format::Pdf);
        }

        #[unsafe(method(closePreview:))]
        fn close_preview(&self, _: Option<&AnyObject>) {
            // Unlike `close`, this asks `windowShouldClose:` first.
            self.ivars().window.performClose(None);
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
                return ivars.picture.set_tool(TOOLS[index].2);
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
    }
);

impl Preview {
    fn new(mtm: MainThreadMarker, shot: Shot) -> Retained<Self> {
        let Shot { frame, scale, note } = shot;
        let frame = Arc::new(frame);
        let picture = CGSize::new(frame.width as f64 / scale, frame.height as f64 / scale);
        let screen =
            NSScreen::mainScreen(mtm).map_or(CGSize::new(1280.0, 800.0), |s| s.visibleFrame().size);
        // Room for a scrollbar next to a tall picture.
        let size = CGSize::new(
            (picture.width + 16.0).clamp(MIN_WIDTH, (screen.width * 0.85).max(MIN_WIDTH)),
            (picture.height + BAR_HEIGHT + TOOLBAR_HEIGHT)
                .clamp(320.0, (screen.height * 0.85).max(320.0)),
        );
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
        window.setContentMinSize(CGSize::new(MIN_WIDTH, 280.0));

        let status = NSTextField::labelWithString(ns_string!(""), mtm);
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        status.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        status.setFrame(CGRect::new(
            CGPoint::new(14.0, 17.0),
            CGSize::new(size.width - 4.0 * BUTTON.width - 32.0, 18.0),
        ));
        status.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);

        let (color, width) = (COLORS[0].1, WIDTHS[1].1);
        let picture = PictureView::new(mtm, frame.clone(), scale, Style { color, width });
        let this = Self::alloc(mtm).set_ivars(PreviewIvars {
            frame: frame.clone(),
            scale,
            window: window.clone(),
            status: status.clone(),
            picture: picture.clone(),
            color: Cell::new(color),
            width: Cell::new(width),
            exported: Cell::new(0),
            busy: Cell::new(false),
            hidden: Cell::new(false),
        });
        // SAFETY: the designated initializer of NSObject.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        window.setDelegate(Some(ProtocolObject::from_ref(&*this)));
        if let Some(content) = window.contentView() {
            content.addSubview(&scroll_view(mtm, &picture, size));
            this.add_tools(mtm, &content, size);
            this.add_buttons(mtm, &content, size.width);
            content.addSubview(&status);
        }

        let pixels = format!("{} × {} px", frame.width, frame.height);
        match note {
            Some(note) => {
                this.set_status(&note);
                window.setSubtitle(&NSString::from_str(&pixels));
            }
            None => this.set_status(&pixels),
        }
        window.makeFirstResponder(Some(&picture));
        window.center();
        this
    }

    fn add_buttons(&self, mtm: MainThreadMarker, content: &NSView, width: f64) {
        let command = NSEventModifierFlags::Command;
        let none = NSEventModifierFlags::empty();
        let buttons: [(&str, Sel, &str, NSEventModifierFlags); 4] = [
            ("Close", sel!(closePreview:), "\u{1b}", none),
            ("Save PDF", sel!(savePdf:), "", none),
            ("Save PNG", sel!(savePng:), "s", command),
            ("Copy", sel!(copyImage:), "c", command),
        ];
        for (i, (title, action, key, modifiers)) in buttons.into_iter().enumerate() {
            // SAFETY: this object implements the action. It outlives the window, which it owns.
            let button = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str(title),
                    Some(self),
                    Some(action),
                    mtm,
                )
            };
            button.setKeyEquivalent(&NSString::from_str(key));
            button.setKeyEquivalentModifierMask(modifiers);
            let x = width - 12.0 - (i + 1) as f64 * BUTTON.width;
            button.setFrame(CGRect::new(CGPoint::new(x, 10.0), BUTTON));
            button.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
            content.addSubview(&button);
        }
    }

    /// The row above the picture.
    fn add_tools(&self, mtm: MainThreadMarker, content: &NSView, window: CGSize) {
        let tools = choices(
            mtm,
            self,
            Row::Tool,
            &TOOLS.map(|(image, name, _)| symbol(image, name)),
            &TOOLS.map(|(_, name, _)| name),
        );
        let colors = choices(
            mtm,
            self,
            Row::Color,
            &COLORS.each_ref().map(swatch),
            &COLORS.map(|(name, _)| name),
        );
        let widths = choices(
            mtm,
            self,
            Row::Width,
            &WIDTHS.each_ref().map(dot),
            &WIDTHS.map(|(name, _)| name),
        );
        widths.setSelectedSegment(1);
        let [undo, redo] = [
            // An upper case key means that Shift is held.
            ("arrow.uturn.backward", "Undo", sel!(undoMark:), "z"),
            ("arrow.uturn.forward", "Redo", sel!(redoMark:), "Z"),
        ]
        .map(|(image, name, action, key)| {
            // SAFETY: as for the buttons below the picture.
            let button = unsafe {
                NSButton::buttonWithImage_target_action(
                    &symbol(image, name),
                    Some(self),
                    Some(action),
                    mtm,
                )
            };
            button.setToolTip(Some(&NSString::from_str(name)));
            button.setKeyEquivalent(&NSString::from_str(key));
            button.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
            button
        });

        let mut x = 14.0;
        let views: [&NSView; 5] = [&tools, &colors, &widths, &undo, &redo];
        for (view, gap) in views.into_iter().zip([14.0, 14.0, 14.0, 4.0, 0.0]) {
            let size = view.frame().size;
            let y = window.height - (TOOLBAR_HEIGHT + size.height) / 2.0;
            view.setFrameOrigin(CGPoint::new(x, y));
            view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
            content.addSubview(view);
            x += size.width + gap;
        }
    }

    fn has_unsaved_marks(&self) -> bool {
        let ivars = self.ivars();
        ivars.picture.has_unsaved_marks(ivars.exported.get())
    }

    /// What an export needs, ready to be sent to a worker thread.
    fn start_export(&self) -> Export {
        let ivars = self.ivars();
        let (marks, revision) = ivars.picture.marks();
        Export {
            preview: MainThreadBound::new(self.retain(), self.mtm()),
            frame: ivars.frame.clone(),
            scale: ivars.scale,
            marks,
            revision,
        }
    }

    fn set_hidden(&self, hidden: bool) {
        let window = &self.ivars().window;
        if hidden && window.isVisible() {
            window.orderOut(None);
            self.ivars().hidden.set(true);
        } else if !hidden && self.ivars().hidden.replace(false) {
            window.orderFrontRegardless();
        }
    }

    fn set_status(&self, text: &str) {
        let text = NSString::from_str(text);
        self.ivars().status.setStringValue(&text);
        self.ivars().status.setToolTip(Some(&text));
    }

    /// Shows the outcome of an export.
    fn finished(&self, result: Result<String, String>) {
        self.ivars().busy.set(false);
        match result {
            Ok(message) => self.set_status(&message),
            Err(message) => {
                self.set_status("Not saved.");
                show_error(self.mtm(), "The capture could not be exported", &message);
            }
        }
    }

    fn copy(&self) {
        if self.ivars().busy.replace(true) {
            return;
        }
        self.set_status("Copying…");
        let export = self.start_export();
        run_in_background(move || {
            let data = export
                .picture()
                .and_then(|frame| export::png_data(&frame, export.scale));
            on_main(move |mtm| {
                let result = data.and_then(|data| {
                    let pasteboard = NSPasteboard::generalPasteboard();
                    pasteboard.clearContents();
                    // SAFETY: the type is a constant string.
                    let kind = unsafe { NSPasteboardTypePNG };
                    pasteboard
                        .setData_forType(Some(&NSData::from_vec(data)), kind)
                        .then(|| "Copied.".to_string())
                        .ok_or("The clipboard did not accept the image.".to_string())
                });
                export.finish(mtm, result);
            });
        });
    }

    fn save(&self, format: Format) {
        if self.ivars().busy.replace(true) {
            return;
        }
        let panel = NSSavePanel::savePanel(self.mtm());
        let name = format!("{}.{}", default_name(), format.extension());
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
                let result = saved.map(|()| {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    format!("Saved “{name}”.")
                });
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
    revision: usize,
}

impl Export {
    /// The picture with the drawing on it.
    fn picture(&self) -> Result<Arc<Frame>, String> {
        drawing::flatten(&self.frame, self.scale, &self.marks)
    }

    fn finish(self, mtm: MainThreadMarker, result: Result<String, String>) {
        let preview = self.preview.get(mtm);
        if result.is_ok() {
            preview.ivars().exported.set(self.revision);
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

fn scroll_view(
    mtm: MainThreadMarker,
    picture: &PictureView,
    window: CGSize,
) -> Retained<NSScrollView> {
    let area = CGRect::new(
        CGPoint::new(0.0, BAR_HEIGHT),
        CGSize::new(window.width, window.height - BAR_HEIGHT - TOOLBAR_HEIGHT),
    );
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), area);
    scroll.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    scroll.setHasVerticalScroller(true);
    scroll.setHasHorizontalScroller(true);
    scroll.setAutohidesScrollers(true);
    scroll.setBackgroundColor(&NSColor::underPageBackgroundColor());
    scroll.setDocumentView(Some(picture));
    scroll
}

/// A row of choices of which one is selected, such as the tools. The tag tells the rows apart.
fn choices(
    mtm: MainThreadMarker,
    target: &Preview,
    row: Row,
    images: &[Retained<NSImage>],
    names: &[&str],
) -> Retained<NSSegmentedControl> {
    // SAFETY: the target implements `chooseStyle:` and outlives the window with the control.
    let control = unsafe {
        NSSegmentedControl::segmentedControlWithImages_trackingMode_target_action(
            &NSArray::from_retained_slice(images),
            NSSegmentSwitchTracking::SelectOne,
            Some(target),
            Some(sel!(chooseStyle:)),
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

fn symbol(name: &str, description: &str) -> Retained<NSImage> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        Some(&NSString::from_str(description)),
    )
    .unwrap_or_default()
}

fn swatch(&(name, (r, g, b)): &(&str, Color)) -> Retained<NSImage> {
    let color = NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, 1.0);
    let palette = NSArray::from_retained_slice(&[color]);
    circle(
        name,
        &NSImageSymbolConfiguration::configurationWithPaletteColors(&palette),
    )
}

/// A dot that grows with the line width.
fn dot(&(name, width): &(&str, f64)) -> Retained<NSImage> {
    // SAFETY: the weight is a constant.
    let weight = unsafe { NSFontWeightRegular };
    circle(
        name,
        &NSImageSymbolConfiguration::configurationWithPointSize_weight(3.0 + width * 1.5, weight),
    )
}

fn circle(name: &str, configuration: &NSImageSymbolConfiguration) -> Retained<NSImage> {
    let image = symbol("circle.fill", name);
    image
        .imageWithSymbolConfiguration(configuration)
        .unwrap_or(image)
}

/// For example `Jhotpot 2026-12-23 at 11.47.00`.
fn default_name() -> String {
    let formatter = NSDateFormatter::new();
    // A fixed locale, so the digits and calendar do not depend on the user's settings.
    formatter.setLocale(Some(&NSLocale::localeWithLocaleIdentifier(ns_string!(
        "en_US_POSIX"
    ))));
    formatter.setDateFormat(Some(ns_string!("'Jhotpot' yyyy-MM-dd 'at' HH.mm.ss")));
    formatter.stringFromDate(&NSDate::now()).to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_name_has_the_documented_shape() {
        let name = super::default_name();
        let shape: String = name
            .chars()
            .map(|c| if c.is_ascii_digit() { '0' } else { c })
            .collect();
        assert_eq!(shape, "Jhotpot 0000-00-00 at 00.00.00");
    }
}

//! The preview window: a scrollable picture with Copy, Save PNG, Save PDF and Close.

use std::cell::{Cell, OnceCell};
use std::path::Path;
use std::sync::Arc;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSButton, NSColor, NSEventModifierFlags,
    NSGraphicsContext, NSLineBreakMode, NSModalResponse, NSModalResponseOK, NSPasteboard,
    NSPasteboardTypePNG, NSSavePanel, NSScreen, NSScrollView, NSTextField, NSView, NSWindow,
    NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGContext;
use objc2_foundation::{
    NSArray, NSData, NSDate, NSDateFormatter, NSLocale, NSNotification, NSObject, NSObjectProtocol,
    NSString, ns_string,
};
use objc2_uniform_type_identifiers::UTType;

use crate::capture::{Shot, to_image};
use crate::export::{self, Format};
use crate::permissions::{activate, show_error};
use crate::stitch::Frame;
use crate::{on_main, preview_closed, run_in_background};

const BAR_HEIGHT: f64 = 52.0;
const BUTTON: CGSize = CGSize::new(96.0, 32.0);

struct PictureIvars {
    frame: Arc<Frame>,
    scale: f64,
}

define_class!(
    // SAFETY: NSView allows subclassing, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PictureIvars]
    #[name = "JhotpotPictureView"]
    struct PictureView;

    // The signatures match those of NSView.
    impl PictureView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, dirty: CGRect) {
            self.draw_rows(dirty);
        }
    }
);

impl PictureView {
    /// Draws only the rows that are needed, so a very tall picture stays cheap.
    fn draw_rows(&self, dirty: CGRect) {
        let PictureIvars { frame, scale } = self.ivars();
        let first = (dirty.min().y * scale).floor().max(0.0) as usize;
        let last = ((dirty.max().y * scale).ceil().max(0.0) as usize).min(frame.height);
        if first >= last {
            return;
        }
        let (Some(image), Some(context)) = (
            to_image(frame, first, last - first),
            NSGraphicsContext::currentContext(),
        ) else {
            return;
        };
        let context = context.CGContext();
        let context = Some(&*context);
        let size = CGSize::new(frame.width as f64 / scale, (last - first) as f64 / scale);
        // CoreGraphics draws images upside down in a flipped view.
        CGContext::save_g_state(context);
        CGContext::translate_ctm(context, 0.0, last as f64 / scale);
        CGContext::scale_ctm(context, 1.0, -1.0);
        CGContext::draw_image(context, CGRect::new(CGPoint::ZERO, size), Some(&image));
        CGContext::restore_g_state(context);
    }
}

pub struct PreviewIvars {
    id: usize,
    frame: Arc<Frame>,
    scale: f64,
    window: OnceCell<Retained<NSWindow>>,
    status: OnceCell<Retained<NSTextField>>,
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
    pub struct Preview;

    unsafe impl NSObjectProtocol for Preview {}

    // SAFETY: the signature matches the protocol.
    unsafe impl NSWindowDelegate for Preview {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _: &NSNotification) {
            // Later, because this object must survive the call it is in.
            let id = self.ivars().id;
            on_main(move |_| preview_closed(id));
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
            if let Some(window) = self.window() {
                window.close();
            }
        }
    }
);

impl Preview {
    pub fn show(mtm: MainThreadMarker, id: usize, shot: Shot) -> Retained<Self> {
        let Shot { frame, scale, note } = shot;
        let frame = Arc::new(frame);
        let this = Self::alloc(mtm).set_ivars(PreviewIvars {
            id,
            frame: frame.clone(),
            scale,
            window: OnceCell::new(),
            status: OnceCell::new(),
            busy: Cell::new(false),
            hidden: Cell::new(false),
        });
        // SAFETY: the designated initializer of NSObject.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };

        let picture = CGSize::new(frame.width as f64 / scale, frame.height as f64 / scale);
        let screen =
            NSScreen::mainScreen(mtm).map_or(CGSize::new(1280.0, 800.0), |s| s.visibleFrame().size);
        // Room for a scrollbar next to a tall picture.
        let size = CGSize::new(
            (picture.width + 16.0).clamp(560.0, (screen.width * 0.85).max(560.0)),
            (picture.height + BAR_HEIGHT).clamp(320.0, (screen.height * 0.85).max(320.0)),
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
        window.setContentMinSize(CGSize::new(560.0, 240.0));
        window.setDelegate(Some(ProtocolObject::from_ref(&*this)));

        if let Some(content) = window.contentView() {
            let scroll = scroll_view(mtm, frame.clone(), scale, picture, size);
            content.addSubview(&scroll);
            this.add_buttons(mtm, &content, size.width);
            let status = NSTextField::labelWithString(ns_string!(""), mtm);
            status.setTextColor(Some(&NSColor::secondaryLabelColor()));
            status.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            status.setFrame(CGRect::new(
                CGPoint::new(14.0, 17.0),
                CGSize::new(size.width - 4.0 * BUTTON.width - 32.0, 18.0),
            ));
            status.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
            content.addSubview(&status);
            let _ = this.ivars().status.set(status);
        }
        let _ = this.ivars().window.set(window.clone());

        let pixels = format!("{} × {} px", frame.width, frame.height);
        match note {
            Some(note) => {
                this.set_status(&note);
                window.setSubtitle(&NSString::from_str(&pixels));
            }
            None => this.set_status(&pixels),
        }
        window.center();
        this.bring_to_front();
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

    pub fn id(&self) -> usize {
        self.ivars().id
    }

    fn window(&self) -> Option<&NSWindow> {
        self.ivars().window.get().map(|w| &**w)
    }

    fn bring_to_front(&self) {
        activate(self.mtm());
        if let Some(window) = self.window() {
            window.makeKeyAndOrderFront(None);
            window.orderFrontRegardless();
        }
    }

    /// Takes the window off screen while something else is captured.
    pub fn set_hidden(&self, hidden: bool) {
        let Some(window) = self.window() else { return };
        if hidden && window.isVisible() {
            window.orderOut(None);
            self.ivars().hidden.set(true);
        } else if !hidden && self.ivars().hidden.replace(false) {
            window.orderFrontRegardless();
        }
    }

    fn set_status(&self, text: &str) {
        if let Some(status) = self.ivars().status.get() {
            let text = NSString::from_str(text);
            status.setStringValue(&text);
            status.setToolTip(Some(&text));
        }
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
        let (frame, scale, id) = (self.ivars().frame.clone(), self.ivars().scale, self.id());
        run_in_background(move || {
            let data = export::png_data(&frame, scale);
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
                report(mtm, id, result);
            });
        });
    }

    fn save(&self, format: Format) {
        let Some(window) = self.window() else { return };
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
        let (frame, scale, id) = (self.ivars().frame.clone(), self.ivars().scale, self.id());
        let chosen = panel.clone();
        let handler = RcBlock::new(move |response: NSModalResponse| {
            let path = chosen
                .URL()
                .filter(|_| response == NSModalResponseOK)
                .and_then(|url| url.path());
            let Some(path) = path.map(|p| p.to_string()) else {
                on_main(move |mtm| report(mtm, id, Ok(String::new())));
                return;
            };
            let frame = frame.clone();
            on_main(move |_| {
                with_preview(id, |p| p.set_status("Saving…"));
            });
            run_in_background(move || {
                let path = Path::new(&path);
                let result = export::save(&frame, scale, format, path).map(|()| {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    format!("Saved “{name}”.")
                });
                on_main(move |mtm| report(mtm, id, result));
            });
        });
        panel.beginSheetModalForWindow_completionHandler(window, &handler);
    }
}

fn with_preview(id: usize, f: impl FnOnce(&Preview)) -> bool {
    let preview = crate::find_preview(id);
    preview.inspect(|p| f(p)).is_some()
}

/// Reports to the preview, or with an alert if it was closed and something went wrong.
fn report(mtm: MainThreadMarker, id: usize, result: Result<String, String>) {
    let error = result.clone().err();
    if !with_preview(id, |p| p.finished(result))
        && let Some(message) = error
    {
        show_error(mtm, "The capture could not be exported", &message);
    }
}

fn scroll_view(
    mtm: MainThreadMarker,
    frame: Arc<Frame>,
    scale: f64,
    picture: CGSize,
    window: CGSize,
) -> Retained<NSScrollView> {
    let view = PictureView::alloc(mtm).set_ivars(PictureIvars { frame, scale });
    let bounds = CGRect::new(CGPoint::ZERO, picture);
    // SAFETY: the designated initializer of NSView.
    let view: Retained<PictureView> = unsafe { msg_send![super(view), initWithFrame: bounds] };
    let area = CGRect::new(
        CGPoint::new(0.0, BAR_HEIGHT),
        CGSize::new(window.width, window.height - BAR_HEIGHT),
    );
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), area);
    scroll.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    scroll.setHasVerticalScroller(true);
    scroll.setHasHorizontalScroller(true);
    scroll.setAutohidesScrollers(true);
    scroll.setBackgroundColor(&NSColor::underPageBackgroundColor());
    scroll.setDocumentView(Some(&view));
    scroll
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

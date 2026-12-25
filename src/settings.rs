//! What the user can change, and the window to change it in.
//!
//! Choices are stored by index in the user defaults, so the order of the variants must not change.

use std::cell::{Cell, OnceCell};
use std::path::PathBuf;
use std::time::Duration;

use dispatch2::MainThreadBound;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBackingStoreType, NSButton, NSColor, NSControlStateValueOff, NSControlStateValueOn,
    NSLineBreakMode, NSModalResponseOK, NSOpenPanel, NSPopUpButton, NSScreen, NSScrollView,
    NSSwitch, NSTextField, NSWindow, NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSArray, NSObject, NSObjectProtocol, NSString, NSURL, NSUserDefaults, ns_string,
};
use objc2_service_management::{SMAppService, SMAppServiceStatus};

use crate::access::Access;
use crate::export::{Format, Paper};
use crate::hotkeys::{self, ACTIONS};
use crate::look::Card;
use crate::permissions::{activate, show_error};
use crate::recorder::{HINT, Recorder};
use crate::sheet::{GAP, MARGIN, Rows, WIDTH, button, card, heading};
use crate::threads::later;

/// What happens to a finished capture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum After {
    #[default]
    Preview,
    Copy,
    Save,
}

impl After {
    const ALL: [(Self, &str); 3] = [
        (Self::Preview, "Show a preview"),
        (Self::Copy, "Copy to the clipboard"),
        (Self::Save, "Save to a folder"),
    ];
}

const PAPERS: [(Paper, &str); 3] = [
    (Paper::A4, "A4"),
    (Paper::Letter, "US Letter"),
    (Paper::Long, "One long page"),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub after: After,
    /// Save as PDF instead of PNG when saving without a preview.
    save_pdf: bool,
    pub folder: PathBuf,
    pub paper: Paper,
    /// Leave the tabs and toolbar of browsers out of Capture Visible Part.
    pub only_page: bool,
    /// Give pages more time to load while scrolling.
    pub slow_pages: bool,
}

impl Settings {
    pub fn load() -> Self {
        let defaults = NSUserDefaults::standardUserDefaults();
        let index = |key| defaults.integerForKey(key).max(0) as usize;
        Self {
            after: pick(&After::ALL, index(ns_string!("afterCapture"))),
            save_pdf: defaults.boolForKey(ns_string!("saveAsPdf")),
            folder: defaults
                .stringForKey(ns_string!("folder"))
                .map_or_else(default_folder, |path| PathBuf::from(path.to_string())),
            paper: pick(&PAPERS, index(ns_string!("paper"))),
            only_page: defaults.boolForKey(ns_string!("onlyPage")),
            slow_pages: defaults.boolForKey(ns_string!("slowPages")),
        }
    }

    fn store(&self) {
        let defaults = NSUserDefaults::standardUserDefaults();
        let after = position(&After::ALL, self.after);
        defaults.setInteger_forKey(after, ns_string!("afterCapture"));
        defaults.setBool_forKey(self.save_pdf, ns_string!("saveAsPdf"));
        defaults.setInteger_forKey(position(&PAPERS, self.paper), ns_string!("paper"));
        defaults.setBool_forKey(self.only_page, ns_string!("onlyPage"));
        defaults.setBool_forKey(self.slow_pages, ns_string!("slowPages"));
        store_text(ns_string!("folder"), &self.folder.to_string_lossy());
    }

    /// The file format for saving without a preview.
    pub fn format(&self) -> Format {
        if self.save_pdf {
            Format::Pdf(self.paper)
        } else {
            Format::Png
        }
    }
}

/// Keeps a text in the user defaults.
pub fn store_text(key: &NSString, text: &str) {
    let text = NSString::from_str(text);
    // SAFETY: a string is a valid type for the defaults.
    unsafe { NSUserDefaults::standardUserDefaults().setObject_forKey(Some(&text), key) };
}

/// Unlike the desktop and documents, macOS does not guard this folder with another question.
fn default_folder() -> PathBuf {
    std::env::home_dir().unwrap_or_default().join("Pictures")
}

/// The choice at `index`, or the first one if a stored index is not valid.
fn pick<T: Copy>(choices: &[(T, &str)], index: usize) -> T {
    choices.get(index).unwrap_or(&choices[0]).0
}

fn position<T: Copy + PartialEq>(choices: &[(T, &str)], value: T) -> isize {
    choices.iter().position(|c| c.0 == value).unwrap_or(0) as isize
}

fn opens_at_login() -> bool {
    // SAFETY: no preconditions.
    let status = unsafe { SMAppService::mainAppService().status() };
    status == SMAppServiceStatus::Enabled || status == SMAppServiceStatus::RequiresApproval
}

fn set_open_at_login(on: bool) -> Result<(), String> {
    // SAFETY: no preconditions.
    unsafe {
        let service = SMAppService::mainAppService();
        let result = if on {
            service.registerAndReturnError()
        } else {
            service.unregisterAndReturnError()
        };
        result.map_err(|e| e.localizedDescription().to_string())?;
        if on && service.status() == SMAppServiceStatus::RequiresApproval {
            // The user turned it off there before, so only the user can turn it on again.
            SMAppService::openSystemSettingsLoginItems();
        }
    }
    Ok(())
}

struct Controls {
    window: Retained<NSWindow>,
    /// Everything in the window.
    page: Retained<Card>,
    access: Retained<Access>,
    /// The cards below the permissions.
    cards: [Retained<Card>; 3],
    /// The permissions are being checked every second.
    watching: Cell<bool>,
    after: Retained<NSPopUpButton>,
    format: Retained<NSPopUpButton>,
    folder: Retained<NSTextField>,
    choose: Retained<NSButton>,
    paper: Retained<NSPopUpButton>,
    only_page: Retained<NSSwitch>,
    slow_pages: Retained<NSSwitch>,
    login: Retained<NSSwitch>,
    shortcuts: [Retained<Recorder>; 3],
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = OnceCell<Controls>]
    #[name = "JhotpotSettings"]
    /// Owns the settings window and handles its controls.
    struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    // Control actions, all with the standard signature.
    impl Controller {
        #[unsafe(method(settingChanged:))]
        fn setting_changed(&self, _: Option<&AnyObject>) {
            self.read().store();
            self.enable_what_counts();
        }

        #[unsafe(method(chooseFolder:))]
        fn choose_folder(&self, _: Option<&AnyObject>) {
            let mut settings = self.read();
            let panel = NSOpenPanel::openPanel(self.mtm());
            panel.setCanChooseFiles(false);
            panel.setCanChooseDirectories(true);
            panel.setCanCreateDirectories(true);
            panel.setPrompt(Some(ns_string!("Choose")));
            panel.setDirectoryURL(NSURL::from_directory_path(&settings.folder).as_deref());
            if panel.runModal() == NSModalResponseOK
                && let Some(path) = panel.URL().and_then(|url| url.path())
            {
                settings.folder = PathBuf::from(path.to_string());
                settings.store();
                self.show_folder(&settings);
            }
        }

        #[unsafe(method(resetShortcuts:))]
        fn reset_shortcuts(&self, _: Option<&AnyObject>) {
            let controls = self.controls();
            // Ends recording.
            controls.window.makeFirstResponder(None);
            hotkeys::reset();
            crate::use_shortcuts();
            controls.shortcuts.iter().for_each(|recorder| recorder.refresh());
        }

        #[unsafe(method(loginChanged:))]
        fn login_changed(&self, _: Option<&AnyObject>) {
            let login = &self.controls().login;
            if let Err(message) = set_open_at_login(is_on(login)) {
                show_error(self.mtm(), "This could not be changed", &message);
            }
            set_on(login, opens_at_login());
        }
    }
);

thread_local! {
    /// Created when first opened, then kept.
    static WINDOW: OnceCell<Retained<Controller>> = const { OnceCell::new() };
}

/// Opens the settings window. The permissions are at the top, so this is also where to go when one
/// is missing.
pub fn show(mtm: MainThreadMarker) {
    let controller = WINDOW.with(|w| w.get_or_init(|| Controller::new(mtm)).clone());
    // Can be changed in System Settings too.
    set_on(&controller.controls().login, opens_at_login());
    if controller.controls().access.refresh() {
        controller.lay_out();
    }
    activate(mtm);
    controller.controls().window.makeKeyAndOrderFront(None);
    keep_watching();
}

/// Opens the window on the very first start, for the permissions.
pub fn show_once(mtm: MainThreadMarker) {
    let defaults = NSUserDefaults::standardUserDefaults();
    let key = ns_string!("welcomed");
    if !defaults.boolForKey(key) {
        defaults.setBool_forKey(true, key);
        show(mtm);
    }
}

/// Keeps the permissions up to date while the window is open. Call it after bringing the window
/// back.
pub fn keep_watching() {
    if let Some(controller) = WINDOW.with(|w| w.get().cloned())
        && !controller.controls().watching.get()
    {
        controller.watch();
    }
}

/// The settings window, if it was ever opened.
pub fn window() -> Option<Retained<NSWindow>> {
    WINDOW.with(|w| w.get().map(|c| c.controls().window.clone()))
}

fn is_on(button: &NSSwitch) -> bool {
    button.state() == NSControlStateValueOn
}

fn set_on(button: &NSSwitch, on: bool) {
    button.setState(if on {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
}

impl Controller {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(OnceCell::new());
        // SAFETY: the designated initializer of NSObject.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        let settings = Settings::load();

        let after = this.popup(
            &After::ALL.map(|c| c.1),
            position(&After::ALL, settings.after),
        );
        let format = this.popup(&["PNG", "PDF"], settings.save_pdf as isize);
        let choose = button(mtm, "Choose…", &this, sel!(chooseFolder:));
        let paper = this.popup(&PAPERS.map(|c| c.1), position(&PAPERS, settings.paper));
        let captures = card(mtm, 2, 2);
        let mut rows = Rows::new(captures.clone());
        rows.add(
            "After a capture",
            "Problems always open the preview.",
            &after,
        );
        // The path is filled in below.
        let folder = rows.add("Save to", "…", &choose);
        folder.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        folder.setMaximumNumberOfLines(1);
        rows.add("Save as", "", &format);
        rows.add("PDF pages", "", &paper);

        let changed = sel!(settingChanged:);
        let only_page = this.switch(settings.only_page, changed);
        let slow_pages = this.switch(settings.slow_pages, changed);
        let login = this.switch(false, sel!(loginChanged:));
        let options = card(mtm, 2, 1);
        let mut rows = Rows::new(options.clone());
        rows.add(
            "Hide browser tabs and toolbar",
            "When you capture a window. Needs Accessibility.",
            &only_page,
        );
        rows.add(
            "Wait longer for slow pages",
            "For entire pages that load while you scroll.",
            &slow_pages,
        );
        rows.add("Open at login", "", &login);
        let keys = card(mtm, 1, 3);
        let mut rows = Rows::new(keys.clone());
        let reset = button(mtm, "Reset", &this, sel!(resetShortcuts:));
        let message = rows.add("Shortcuts", HINT, &reset);
        let shortcuts = ACTIONS.map(|action| {
            let recorder = Recorder::new(mtm, action, &message);
            rows.add(action.name, "", &recorder);
            recorder
        });

        // SAFETY: the designated initializer, called once on a new object. We own the window
        // through `Retained`, so AppKit must not release it as well.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                CGRect::new(CGPoint::ZERO, CGSize::new(WIDTH, 100.0)),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::FullSizeContentView,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        window.setTitle(ns_string!("Jhotpot Settings"));
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setTitlebarAppearsTransparent(true);

        let page = Card::new(mtm, CGSize::ZERO, &NSColor::windowBackgroundColor(), 0.0);
        let heading = heading(
            mtm,
            "Settings",
            "Choose how Jhotpot takes pictures and what happens to them. Everything stays on \
             this Mac: Jhotpot never uses the network.",
        );
        page.add(&heading, MARGIN, 0.0);
        let access = Access::new(mtm);
        page.add(access.card(), MARGIN, heading.frame().size.height);
        page.addSubview(&captures);
        page.addSubview(&options);
        page.addSubview(&keys);
        // Only scrolls on a small screen.
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), CGRect::ZERO);
        scroll.setAutomaticallyAdjustsContentInsets(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setDrawsBackground(false);
        scroll.setDocumentView(Some(&page));
        window.setContentView(Some(&scroll));

        let _ = this.ivars().set(Controls {
            window,
            page,
            access,
            cards: [captures, options, keys],
            watching: Cell::new(false),
            after,
            format,
            folder,
            choose,
            paper,
            only_page,
            slow_pages,
            login,
            shortcuts,
        });
        this.show_folder(&settings);
        this.enable_what_counts();
        this.lay_out();
        this.controls().window.center();
        this
    }

    /// Places everything below the permissions, whose height depends on what is missing, and makes
    /// the window fit. Its upper edge stays where it is.
    fn lay_out(&self) {
        let Controls {
            window,
            page,
            access,
            cards,
            ..
        } = self.controls();
        let mut y = access.card().frame().max().y + GAP;
        for card in cards {
            card.setFrameOrigin(CGPoint::new(MARGIN, y));
            y += card.frame().size.height + GAP;
        }
        let height = y - GAP + MARGIN;
        page.setFrameSize(CGSize::new(WIDTH, height));
        let screen = window.screen().or(NSScreen::mainScreen(self.mtm()));
        let space = screen.map_or(height, |s| s.visibleFrame().size.height - 20.0);
        let old = window.frame();
        let size = CGSize::new(WIDTH, height.min(space));
        // The content goes up to the upper edge of the window, so the sizes are the same.
        let origin = CGPoint::new(old.origin.x, old.max().y - size.height);
        window.setFrame_display(CGRect::new(origin, size), true);
        page.scrollPoint(CGPoint::ZERO);
    }

    /// Looks at the permissions once a second while the window is open, because macOS does not tell
    /// when they change.
    fn watch(&self) {
        let controls = self.controls();
        if !controls.window.isVisible() {
            return controls.watching.set(false);
        }
        controls.watching.set(true);
        if controls.access.refresh() {
            self.lay_out();
        }
        let this = MainThreadBound::new(self.retain(), self.mtm());
        later(Duration::from_secs(1), move |mtm| this.get(mtm).watch());
    }

    fn popup(&self, choices: &[&str], selected: isize) -> Retained<NSPopUpButton> {
        let mtm = self.mtm();
        let popup =
            NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), CGRect::ZERO, false);
        let titles: Vec<_> = choices.iter().map(|c| NSString::from_str(c)).collect();
        popup.addItemsWithTitles(&NSArray::from_retained_slice(&titles));
        popup.selectItemAtIndex(selected);
        // SAFETY: this object implements the action and is never released.
        unsafe {
            popup.setTarget(Some(self));
            popup.setAction(Some(sel!(settingChanged:)));
        }
        popup.sizeToFit();
        popup
    }

    fn switch(&self, on: bool, action: Sel) -> Retained<NSSwitch> {
        let switch = NSSwitch::new(self.mtm());
        set_on(&switch, on);
        // SAFETY: this object implements the actions and is never released.
        unsafe {
            switch.setTarget(Some(self));
            switch.setAction(Some(action));
        }
        switch.sizeToFit();
        switch
    }

    /// The folder and the format only matter when saving without a preview.
    fn enable_what_counts(&self) {
        let c = self.controls();
        let saves = self.read().after == After::Save;
        c.format.setEnabled(saves);
        c.choose.setEnabled(saves);
    }

    fn controls(&self) -> &Controls {
        self.ivars().get().expect("set in `new`")
    }

    /// The settings as shown in the window.
    fn read(&self) -> Settings {
        let c = self.controls();
        let index = |popup: &NSPopUpButton| popup.indexOfSelectedItem().max(0) as usize;
        Settings {
            after: pick(&After::ALL, index(&c.after)),
            save_pdf: index(&c.format) == 1,
            paper: pick(&PAPERS, index(&c.paper)),
            only_page: is_on(&c.only_page),
            slow_pages: is_on(&c.slow_pages),
            // Shown shortened, so take it from where it is stored.
            folder: Settings::load().folder,
        }
    }

    fn show_folder(&self, settings: &Settings) {
        let path = settings.folder.to_string_lossy();
        let home = std::env::home_dir().unwrap_or_default();
        let short = match settings.folder.strip_prefix(&home) {
            Ok(rest) if !home.as_os_str().is_empty() => format!("~/{}", rest.display()),
            _ => path.to_string(),
        };
        let folder = &self.controls().folder;
        folder.setStringValue(&NSString::from_str(&short));
        folder.setToolTip(Some(&NSString::from_str(&path)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_choices_keep_their_meaning() {
        // Changing these indexes would change what users have chosen.
        assert_eq!(
            After::ALL.map(|c| c.0),
            [After::Preview, After::Copy, After::Save]
        );
        assert_eq!(PAPERS.map(|c| c.0), [Paper::A4, Paper::Letter, Paper::Long]);
        for (value, _) in PAPERS {
            assert_eq!(pick(&PAPERS, position(&PAPERS, value) as usize), value);
        }
        assert_eq!(pick(&After::ALL, 99), After::Preview);
    }
}

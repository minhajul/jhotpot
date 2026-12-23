//! What the user can change, and the window to change it in.
//!
//! Choices are stored by index in the user defaults, so the order of the variants must not change.

use std::cell::OnceCell;
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSButton, NSColor, NSControlStateValueOff, NSControlStateValueOn, NSLineBreakMode,
    NSModalResponseOK, NSOpenPanel, NSPopUpButton, NSSwitch, NSTextField, NSView, NSWindow,
};
use objc2_core_foundation::{CGRect, CGSize};
use objc2_foundation::{
    NSArray, NSObject, NSObjectProtocol, NSString, NSURL, NSUserDefaults, ns_string,
};
use objc2_service_management::{SMAppService, SMAppServiceStatus};

use crate::export::{Format, Paper};
use crate::look::Card;
use crate::permissions::{activate, show_error};
use crate::sheet::{INNER, Sheet, add_right, button};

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
        let folder = NSString::from_str(&self.folder.to_string_lossy());
        // SAFETY: a string is a valid type for the defaults.
        unsafe { defaults.setObject_forKey(Some(&folder), ns_string!("folder")) };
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

pub struct Controls {
    window: Retained<NSWindow>,
    after: Retained<NSPopUpButton>,
    format: Retained<NSPopUpButton>,
    folder: Retained<NSTextField>,
    choose: Retained<NSButton>,
    paper: Retained<NSPopUpButton>,
    only_page: Retained<NSSwitch>,
    slow_pages: Retained<NSSwitch>,
    login: Retained<NSSwitch>,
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
            let folder = NSString::from_str(&settings.folder.to_string_lossy());
            panel.setDirectoryURL(Some(&NSURL::fileURLWithPath(&folder)));
            if panel.runModal() == NSModalResponseOK
                && let Some(path) = panel.URL().and_then(|url| url.path())
            {
                settings.folder = PathBuf::from(path.to_string());
                settings.store();
                self.show_folder(&settings);
            }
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

/// Opens the settings window.
pub fn show(mtm: MainThreadMarker) {
    let controller = WINDOW.with(|w| w.get_or_init(|| Controller::new(mtm)).clone());
    // Can be changed in System Settings too.
    set_on(&controller.controls().login, opens_at_login());
    activate(mtm);
    controller.controls().window.makeKeyAndOrderFront(None);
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

/// Heights of a row with an explanation and of one without.
const TALL: f64 = 62.0;
const SHORT: f64 = 46.0;

/// Fills a card with rows from the top down, with a line between them.
struct Rows<'a> {
    sheet: &'a Sheet,
    card: Retained<Card>,
    y: f64,
}

impl Rows<'_> {
    /// Adds a row and returns its explanation.
    fn add(&mut self, name: &str, about: &str, control: &NSView) -> Retained<NSTextField> {
        let height = if about.is_empty() { SHORT } else { TALL };
        if self.y > 0.0 {
            let mtm = control.mtm();
            let line = CGSize::new(INNER - 32.0, 1.0);
            self.card.add(
                &Card::new(mtm, line, &NSColor::separatorColor(), 0.0),
                16.0,
                self.y,
            );
        }
        let about = self.sheet.name(&self.card, self.y, name, about);
        add_right(&self.card, control, self.y + height / 2.0);
        self.y += height;
        about
    }
}

impl Controller {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(OnceCell::new());
        // SAFETY: the designated initializer of NSObject.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        let settings = Settings::load();
        let mut sheet = Sheet::new(
            mtm,
            "Settings",
            "Choose what happens to a finished capture, and how windows and pages are captured. \
             Changes apply right away.",
        );

        let after = this.popup(
            &After::ALL.map(|c| c.1),
            position(&After::ALL, settings.after),
        );
        let format = this.popup(&["PNG", "PDF"], settings.save_pdf as isize);
        let choose = button(mtm, "Choose…", &this, sel!(chooseFolder:));
        let paper = this.popup(&PAPERS.map(|c| c.1), position(&PAPERS, settings.paper));
        let card = sheet.card(2.0 * TALL + 2.0 * SHORT);
        let mut rows = Rows {
            sheet: &sheet,
            card,
            y: 0.0,
        };
        rows.add(
            "After a capture",
            "Copying or saving skips the preview.",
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
        let card = sheet.card(2.0 * TALL + SHORT);
        let mut rows = Rows {
            sheet: &sheet,
            card,
            y: 0.0,
        };
        rows.add(
            "Hide browser tabs and toolbar",
            "For Capture Visible Part. Needs Accessibility.",
            &only_page,
        );
        rows.add(
            "Wait longer for slow pages",
            "For entire pages that load while you scroll.",
            &slow_pages,
        );
        rows.add("Open at login", "", &login);

        sheet.space(10.0);
        let note = sheet.paragraph(
            "If part of a capture may be wrong, the preview always opens to tell you.",
            12.0,
            INNER - 130.0,
        );
        sheet.add(&note, 0.0);
        sheet.space(34.0);
        let window = sheet.into_window("Jhotpot Settings");
        let _ = this.ivars().set(Controls {
            window,
            after,
            format,
            folder,
            choose,
            paper,
            only_page,
            slow_pages,
            login,
        });
        this.show_folder(&settings);
        this.enable_what_counts();
        this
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

<img src="assets/icon.svg" width="96" height="96" alt="">

# Jhotpot

**The whole page, in one screenshot.** Jhotpot is a small Mac menu bar app that scrolls a page for
you, takes pictures on the way down, and joins them into one tall image. It captures single windows
and selections too.

- **Works outside the browser too.** It is made for anything that scrolls, not just web pages.
- **You can watch it work.** A small panel shows the page growing, and where each picture was joined.
- **Honest about problems.** If part of a page could not be joined reliably, Jhotpot stops and tells
  you.
- **Draw on it and crop it.** Arrows, boxes, pen, text, and a black box that really removes what it
  covers.
- **Copy the text.** Drag over it in a picture, and paste it as text.
- **All your captures in one window.** Go through what you saved, and draw on it later. They stay
  ordinary files in your own folders.
- **Small and private.** About 0.8 MB, practically no CPU when idle, and it never uses the network.

[Install](#install) · [Capture](#capture) · [Captures](#captures) · [Draw and crop](#draw-and-crop) ·
[Settings](#settings) · [Permissions](#permissions) · [Limitations](#limitations)

> [!NOTE]
> Jhotpot is new. Joining pages is tested with generated images and with pages of about 15 well-known
> websites in Chrome, but not yet with many other apps and browsers. If a page comes out wrong, please
> [report it](https://github.com/minhajul/jhotpot/issues).

## Install

You need a Mac with Apple silicon (M1 or later) and macOS 14 or later.

1. Download **[Jhotpot.dmg](https://github.com/minhajul/jhotpot/releases/latest/download/Jhotpot.dmg)**
   and open it.
2. Drag Jhotpot to the Applications folder, and open it from there.
3. macOS stops it the first time, because Jhotpot is not registered with Apple, which costs money every
   year. If you trust it, go to **System Settings > Privacy & Security**, scroll down to **Security**,
   and click **Open Anyway**. The button is there for about an hour after you tried to open the app.

Look for two overlapping squares in the menu bar; there is no Dock icon. The first time, the
settings open to help you with the [permissions](#permissions).

Jhotpot does not look for updates by itself. To update, quit it, download it again and replace the app.

### With Homebrew

```sh
brew install minhajul/tap/jhotpot
jhotpot
```

The second line opens the app. macOS does not stop it, because it only checks apps that are marked as
downloads, and Homebrew does not mark this one. To update, quit Jhotpot, run `brew upgrade jhotpot`, and
open it again.

### Build it yourself

macOS does not stop an app that you built on your own Mac. You need [Rust](https://rustup.rs) and
Apple's Command Line Tools (`xcode-select --install`).

```sh
git clone https://github.com/minhajul/jhotpot.git
cd jhotpot
./build.sh
open dist/Jhotpot.app
```

To keep the app, move it to your Applications folder.

## Capture

| Menu        | Shortcut    |                                                        |
| ----------- | ----------- | ------------------------------------------------------ |
| Entire Page | Shift+Cmd+1 | The page in the active window, from top to bottom      |
| Window      | Shift+Cmd+2 | The active window as it looks now                      |
| Selection   | Shift+Cmd+6 | A rectangle that you drag, with its size in pixels     |

You can change these shortcuts in the [settings](#settings).

**While an entire page is captured,** leave the window alone. The panel marks the last two pictures in
yellow and blue, and the part where they were joined in green. Press Stop or Esc to end early and keep
what you have. If Jhotpot cannot find the part that scrolls, it asks you to drag a rectangle over it.

**When it is done,** the picture opens on top of your other captures:

| Action      | Shortcut           |                                                         |
| ----------- | ------------------ | ------------------------------------------------------- |
| Copy        | Cmd+C              | Puts the picture on the clipboard                       |
| Copy text   | Shift+Cmd+C        | Puts all the text in the picture on the clipboard       |
| Save as PNG | Cmd+S              | Saves it at full resolution                             |
| Save as PDF |                    | Splits it into pages, between lines of text if possible |
| Undo, redo  | Cmd+Z, Shift+Cmd+Z | For everything you draw                                 |
| Delete      | Cmd+Delete         | Removes the selected mark, or else the whole capture    |
| Close       | Esc                | Deselects a mark and puts the tool away first           |

Pinch to zoom. A long page has a map on the right: click or drag in it to go somewhere. A yellow strip
at the top warns you if part of the picture may be missing or wrong.

## Captures

**Captures…** in the menu shows the captures you saved, as a stack with the newest on top. Click one, or
use the up and down arrow keys, to see it, draw on it, copy it or save it. Right-click it to show it in
the Finder or to move it to the Trash. **Drag a card** into a folder, a mail or a chat to share it.

- **They are just your files.** Jhotpot keeps no copies and no list, only the names of the folders you
  saved to. It recognises its own PNG files there, also after you rename them, and looks for others
  with Spotlight. PDFs are not shown.
- **Drawing on a saved capture makes a copy.** The original stays as it is. If you hide something, it is
  still visible in the original, so Jhotpot offers to move that to the Trash.
- **Dragging gives away what you see,** with your drawing and crop, also before you save. For that,
  Jhotpot writes a temporary file. It removes old ones at the next start, or at the next drag after an
  hour.
- **A new capture is “Not saved”** until you save it, and gone when you close the window. Jhotpot asks
  first if there are several, or if you have drawn on one.

macOS may ask once whether Jhotpot may read the folder, for example the Desktop. Captures that are only
in iCloud have an empty card until you open them, because macOS has to download them first.

## Draw and crop

| Key | Tool      |                                                         |
| --- | --------- | ------------------------------------------------------- |
| A   | Arrow     | Hold Shift for a straight one                           |
| R   | Rectangle | Hold Shift for a square                                 |
| P   | Pen       |                                                         |
| T   | Text      | Return finishes it, Esc drops it                        |
| H   | Hide      | A black box; the pixels under it are not in the file    |
| C   | Crop      | Drag an edge or a new area; Return when done            |
| X   | Copy text | Drag over the text you want                             |
| V   | Select    | To change what you drew                                 |

To change something, press V and click it, or hold Cmd while you click. Then you can:

- drag it, or move it with the arrow keys
- drag a round handle to change its shape
- choose another colour or width, which also works while you type
- double-click a text to edit it
- press Delete to remove it

**When you crop,** the rest gets dark but stays there until you copy or save. Until then you can choose
Crop again to change it, or press Delete to go back to the whole picture.

The drawing becomes part of the picture when you copy or save it.

**When you copy text,** macOS reads it on your Mac. The very first time, that can take a minute or two.
It knows about 30 languages, but not all: Bangla is one of those that are missing. What you have covered
with a black box is not copied. A simple table keeps its rows, so you can paste it into a spreadsheet.

## Settings

Choose **Settings…** in the menu.

| Setting                       |                                                                       |
| ----------------------------- | --------------------------------------------------------------------- |
| After a capture               | Show a preview, copy to the clipboard, or save to a folder            |
| Save to, Save as              | The folder, and PNG or PDF, for saving without a preview              |
| PDF pages                     | A4, US Letter, or one long page                                       |
| Hide browser tabs and toolbar | Capture only the web page with Shift+Cmd+2                            |
| Wait longer for slow pages    | For entire pages that load while you scroll                           |
| Open at login                 | Start Jhotpot when you log in                                         |

Without a preview, the menu bar icon turns into a check mark for a moment when the picture is ready. If
something may be wrong with it, the preview opens anyway.

**To change a shortcut,** click it at the bottom of the settings and press the new keys. Delete turns it
off, Esc keeps the old one. Jhotpot refuses keys that macOS uses or that apps need, such as Cmd+C.

**About Jhotpot** in the menu shows the version, and has links to the
[privacy policy](https://jhotpot-app.vercel.app/privacy) and to where you can report a problem.

## Permissions

macOS asks before an app may see or scroll other apps. The top of **Settings…** shows what is
allowed and what is missing. As long as something is missing, the menu has a line for it too.

| Permission           | Needed for                                                                    |
| -------------------- | ----------------------------------------------------------------------------- |
| **Screen Recording** | Every capture. macOS calls it Screen & System Audio Recording; Jhotpot does not record sound. |
| **Accessibility**    | Finding and scrolling an entire page, and hiding browser tabs.                |

After you turn on Screen Recording, click **Reopen Jhotpot** to finish.

### If macOS asks again after a rebuild

Without a certificate, macOS takes every build for a different app. The switches in System Settings
still look on, but no longer count. Click **Allow…** in the settings; Jhotpot clears the old answer and
macOS asks again.

To avoid this, make a certificate once. In Keychain Access, choose **Certificate Assistant > Create a
Certificate…** from the menu at the top of the screen, with the name `Jhotpot Dev`, the identity type
**Self-Signed Root** and the certificate type **Code Signing**. `build.sh` uses it from then on. For a
certificate with another name:

```sh
SIGN_IDENTITY="Name of your certificate" ./build.sh
```

## Limitations

- Chrome and similar browsers take a few seconds to say where the page is, the first time in a while.
  The menu bar icon is an hourglass until then.
- Pages that change size or shape while you scroll, as some product pages do, can end early. The
  preview tells you.
- What moves by itself, such as a video, may not fit exactly where two pictures were joined.
- A sidebar that stays in place while the page scrolls is repeated or cut.
- In long blank or repeating parts, the height is an estimate. In rare cases, identical rows can be
  joined at the wrong one without a warning.
- Scrolling is vertical only and stops at 40,000 pixels. A picture that tall can briefly use over 1 GB
  of memory.
- The scrollbar that macOS shows while scrolling is removed. It can stay in the picture where it lies on
  something colourful, or if your Mac is set to always show scrollbars.
- The pointer moves briefly for every scroll and is put back afterwards.
- The captures window shows the newest 500 captures.
- Texts that you draw have a single line.
- Colours are converted to sRGB.

## How it joins pages

1. It finds the part that scrolls and goes to the top.
2. It takes a picture, scrolls by about 70% of the visible height, and waits for the page to settle.
3. It cuts both pictures into thousands of small pieces and counts how far each one moved. Menus that
   stay in place and animations do not agree with the rest, so the real distance stands out. The
   distance it asked for only decides when two answers are equally good.
4. It joins the two where nothing is fixed or moving. Without a clear answer, it goes back up for a
   larger overlap, twice if needed, then stops.

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

**To release a version,** change `version` in `Cargo.toml`, run `cargo build` to update `Cargo.lock`, and
merge that into `main`. GitHub then tests it, builds it with `dmg.sh`, adds it to the
[releases](https://github.com/minhajul/jhotpot/releases), and updates Homebrew. A merge with the same version releases nothing.

Jhotpot is written in Rust on Apple's own frameworks, without a web view or GUI toolkit. The app icon
comes from `assets/icon.svg`; run `assets/make-icon.sh` after changing it.

## Uninstall

Quit Jhotpot, move the app to the Trash, and remove its permissions and settings:

```sh
tccutil reset ScreenCapture com.jhotpot.app
tccutil reset Accessibility com.jhotpot.app
defaults delete com.jhotpot.app
```

If you turned on Open at login, turn it off before you delete the app.

## License

[MIT](LICENSE)

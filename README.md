<img src="assets/icon.svg" width="96" height="96" alt="">

# Jhotpot

**The whole page, in one screenshot.** Jhotpot is a small Mac menu bar app that scrolls a page for
you, takes pictures on the way down, and joins them into one tall image. It captures single windows
and selections too.

- **Works outside the browser too,** with most things that scroll.
- **Honest about problems.** If part of a page could not be joined reliably, Jhotpot stops and tells you.
- **Draw, crop and hide.** Arrows, boxes, pen, text, and a black box that really removes what it covers.
- **Copy the text** out of a picture.
- **All your captures in one window,** as ordinary files in your own folders.
- **Small and private.** About 0.8 MB, practically no CPU when idle, and it never uses the network.

[Install](#install) · [Use](#use) · [Settings](#settings) · [Permissions](#permissions) ·
[Limitations](#limitations) · [Development](#development)

## Install

You need a Mac with Apple silicon (M1 or later) and macOS 14 or later.

> [!IMPORTANT]
> Jhotpot is not registered with Apple, which costs money every year, so Apple has not checked it.
> Only install it if you trust it, whichever way you choose. The source code is all here, and GitHub
> builds the app from it.

### Download

1. Download **[Jhotpot.dmg](https://github.com/minhajul/jhotpot/releases/latest/download/Jhotpot.dmg)**
   and open it.
2. Drag Jhotpot to the Applications folder, and open it from there.
3. macOS stops it the first time. Go to **System Settings > Privacy & Security**, scroll down to
   **Security**, and click **Open Anyway**. The button is there for about an hour after you tried to
   open the app.

To update, quit Jhotpot, download it again and replace the app.

### Homebrew

```sh
brew install minhajul/tap/jhotpot
jhotpot
```

The second line opens the app. macOS does not stop it, because Homebrew does not mark it as a download.
To update, quit Jhotpot, run `brew upgrade jhotpot`, and open it again.

### Build it yourself

You need [Rust](https://rustup.rs) and Apple's Command Line Tools (`xcode-select --install`).

```sh
git clone https://github.com/minhajul/jhotpot.git
cd jhotpot
./build.sh
open dist/Jhotpot.app
```

## Use

Look for two overlapping squares in the menu bar; there is no Dock icon. The first time, the settings
open to help you with the [permissions](#permissions).

### Capture

| Menu        | Shortcut    |                                                    |
| ----------- | ----------- | -------------------------------------------------- |
| Entire Page | Shift+Cmd+1 | The page in the active window, from top to bottom  |
| Window      | Shift+Cmd+2 | The active window as it looks now                  |
| Selection   | Shift+Cmd+6 | A rectangle that you drag                          |

While an entire page is captured, leave the window alone. Press Stop or Esc to end early and keep what
you have. If Jhotpot cannot find the part that scrolls, it asks you to drag a rectangle over it.

The picture then opens on top of your other captures:

| Action           | Shortcut           |                                                         |
| ---------------- | ------------------ | ------------------------------------------------------- |
| Copy             | Cmd+C              | Puts the picture on the clipboard                       |
| Copy all text    | Shift+Cmd+C        | Puts the text in the picture on the clipboard           |
| Save as PNG      | Cmd+S              | Saves it at full resolution                             |
| Save as PDF      |                    | Splits it into pages, between lines of text if possible |
| Undo, redo       | Cmd+Z, Shift+Cmd+Z | For everything you draw                                 |
| Delete           | Cmd+Delete         | Removes the selected mark, or else the whole capture    |
| Close            | Esc                | Deselects a mark and puts the tool away first           |

Pinch to zoom. A yellow strip at the top warns you if part of the picture may be missing or wrong.

### Draw, crop and copy text

| Key | Tool      |                                                      |
| --- | --------- | ---------------------------------------------------- |
| A   | Arrow     | Hold Shift for a straight one                        |
| R   | Rectangle | Hold Shift for a square                              |
| P   | Pen       |                                                      |
| T   | Text      | Return finishes it, Esc drops it                     |
| H   | Hide      | A black box; the pixels under it are not in the file |
| C   | Crop      | Drag an edge or a new area; Return when done         |
| X   | Copy text | Drag over the text you want                          |
| V   | Select    | Move, reshape, recolour or delete what you drew      |

Drawing and crop become part of the picture when you copy or save it. Until then you can change them.

macOS reads the text, on your Mac. The very first time, that can take a minute or two. It knows about 30
languages, depending on your version of macOS, but not Bangla. A simple table keeps its rows, so you can
paste it into a spreadsheet.

### Your captures

**Captures…** in the menu shows what you saved, with the newest on top. Click a card, or use the up and
down arrow keys. **Drag a card** into a folder, a mail or a chat to share what you see.

- **They are just your files.** Jhotpot keeps no copies and no list. It finds its own PNG files in the
  folders you saved to, and others with Spotlight. PDFs are not shown.
- **Drawing on a saved capture makes a copy.** If you hide something, it is still visible in the original,
  so Jhotpot offers to move that to the Trash.
- **A new capture is “Not saved”** until you save it, and gone when you close the window. Jhotpot asks
  first if there are several, or if you have changed one.

## Settings

Choose **Settings…** in the menu.

| Setting                       |                                                            |
| ----------------------------- | ---------------------------------------------------------- |
| After a capture               | Show a preview, copy to the clipboard, or save to a folder |
| Save to, Save as              | The folder, and PNG or PDF, for saving without a preview   |
| PDF pages                     | A4, US Letter, or one long page                            |
| Hide browser tabs and toolbar | Capture only the web page with Shift+Cmd+2                 |
| Wait longer for slow pages    | For entire pages that load while you scroll                |
| Open at login                 | Start Jhotpot when you log in                              |
| Shortcuts                     | Click one and press the new keys. Delete turns it off      |

**About Jhotpot** in the menu shows the version, and links to the
[privacy policy](https://jhotpot-app.vercel.app/privacy).

## Permissions

macOS asks before an app may see or scroll other apps. The top of the settings shows what is missing.

| Permission           | Needed for                                                                 |
| -------------------- | -------------------------------------------------------------------------- |
| **Screen Recording** | Every capture. Jhotpot does not record sound. Click **Reopen Jhotpot** after you allow it. |
| **Accessibility**    | Finding and scrolling an entire page, and hiding browser tabs              |

## Limitations

Joining pages is tested with generated images and with pages of about 15 well-known websites in Chrome,
but not yet with many other apps and browsers. If a page comes out wrong, please
[report it](https://github.com/minhajul/jhotpot/issues).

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

Jhotpot is written in Rust on Apple's own frameworks, without a web view or GUI toolkit. The app icon
comes from `assets/icon.svg`; run `assets/make-icon.sh` after changing it.

**Permissions after a rebuild:** without a certificate, macOS takes every build for a different app and
asks again. To avoid that, make a certificate once in Keychain Access, with **Certificate Assistant >
Create a Certificate…**: name `Jhotpot Dev`, identity type **Self-Signed Root**, certificate type **Code
Signing**. `build.sh` then uses it. For one with another name, set `SIGN_IDENTITY`.

**To release a version,** change `version` in `Cargo.toml`, run `cargo build` to update `Cargo.lock`, and
merge that into `main`. GitHub tests and builds it, adds it to the
[releases](https://github.com/minhajul/jhotpot/releases), and updates Homebrew. A merge with the same
version releases nothing.

## Uninstall

Turn off **Open at login**, quit Jhotpot, and move it to the Trash or run `brew uninstall jhotpot`. To
remove its permissions and settings too:

```sh
tccutil reset ScreenCapture com.jhotpot.app
tccutil reset Accessibility com.jhotpot.app
defaults delete com.jhotpot.app
```

## License

[MIT](LICENSE)

# Jhotpot

A very small macOS menu bar app for screenshots: a window, a selection, or an entire scrolling page
joined into one tall image.

- **Small:** a binary of about 0.6 MB that uses practically no CPU when idle.
- **Native:** written in Rust on Apple's own frameworks. No web view, no GUI toolkit.
- **Private:** no network access, analytics or auto-update.

Jhotpot is new. The code that joins pages is well tested with generated images, but the app has not
been tried with many real apps and websites yet. Bug reports are welcome.

## Install

There are no ready-made downloads yet, so you build it yourself. You need:

- macOS 14 or later
- [Rust](https://rustup.rs)
- the Xcode Command Line Tools: `xcode-select --install`

```sh
git clone https://github.com/minhajul/jhotpot.git
cd jhotpot
./build.sh
open dist/Jhotpot.app
```

To keep it, move `dist/Jhotpot.app` to your Applications folder. The app has no Dock icon; look for
two overlapping squares in the menu bar. A window explains the permissions and shortcuts the first time.

## Use

| Menu item            | Shortcut    | What it captures                                    |
| -------------------- | ----------- | --------------------------------------------------- |
| Capture Entire Page  | Shift+Cmd+1 | The page in the active window, from top to bottom   |
| Capture Visible Part | Shift+Cmd+2 | The active window as it is now                      |
| Capture Selection    | Shift+Cmd+6 | A rectangle that you drag; Esc cancels              |

Each capture opens in a preview window, unless you choose otherwise in Settings:

| Action      | Shortcut |                                                            |
| ----------- | -------- | ---------------------------------------------------------- |
| Copy        | Cmd+C    | Puts the image on the clipboard                            |
| Save as PNG | Cmd+S    | Saves at full resolution                                   |
| Save as PDF |          | Splits into pages, cut between lines of text if possible   |
| Close       | Esc      | Deselects and puts the tool away first, if there is one    |

Pinch to zoom. Next to an entire page is a map of all of it: click or drag there to go somewhere. A
yellow strip tells you if part of a capture may be wrong.

**Drawing:** arrow (A), rectangle (R), pen (P), text (T), and a black box to hide things (H), in six
colours and three line widths. The drawing becomes part of the picture when you copy or save. The black
box replaces the pixels under it, so what it hides is not in the file.

Everything you draw can be changed afterwards. Press V, or hold Cmd for a moment, then:

- Click a mark to select it and drag to move it. The arrow keys move it too, with Shift in larger steps.
- Drag a round handle to change the end of an arrow or the corner of a box.
- Choose another colour or width for the selected mark. This also works while you type.
- Double-click a text to edit it. Return keeps the change and Esc drops it.
- Press Delete to remove the mark.

Hold Shift while drawing for straight arrows and squares. Undo with Cmd+Z, redo with Shift+Cmd+Z.

**Entire pages:** Jhotpot scrolls the page for you, so leave the window alone until it is done. A
small panel shows the page growing: the last two views in yellow and blue, and green where they were
joined. Press Stop or Esc to end early and keep what was captured. If
Jhotpot cannot find the part that scrolls, it asks you to drag a rectangle over it.

## Settings

Open them from the menu (Cmd+, while it is open).

| Setting                       | What it does                                                         |
| ----------------------------- | -------------------------------------------------------------------- |
| After a capture               | Show a preview, copy to the clipboard, or save to a folder           |
| Save as, Save to              | PNG or PDF, and the folder, for saving without a preview             |
| PDF pages                     | A4, US Letter, or one long page                                      |
| Hide browser tabs and toolbar | Capture Visible Part shows only the web page. Needs Accessibility    |
| Wait longer for slow pages    | For entire pages that load pictures while you scroll                 |
| Open at login                 | Starts Jhotpot when you log in                                       |

When a capture is copied or saved without a preview, the menu bar icon briefly turns into a check mark.
If part of it may be wrong, the preview opens anyway to tell you.

## Permissions

**Permissions and Shortcuts…** in the menu shows what is missing and lets you allow it. The window also
opens when a capture needs a permission that is not there.

| Permission                      | Needed for        | Why                                     |
| ------------------------------- | ----------------- | --------------------------------------- |
| Screen & System Audio Recording | Every capture     | To take the picture; no audio is used   |
| Accessibility                   | Entire pages      | To find the scrollable area and scroll  |
|                                 | Hiding tabs       | To find where the web page starts       |

Quit and reopen Jhotpot after turning on screen recording.

### macOS keeps asking after a rebuild

By default the app is signed ad hoc. macOS then sees every rebuild as a different app and can ask for
the permissions again, even though the switches still look on. Choose **Start Over** in the permissions
window, or run this, and allow them again:

```sh
tccutil reset ScreenCapture com.jhotpot.app
tccutil reset Accessibility com.jhotpot.app
```

To avoid this, sign with your own certificate:

```sh
SIGN_IDENTITY="Apple Development: …" ./build.sh
```

## Limitations

The preview tells you when a capture ended early or when part of it may be off.

- Entire pages stop at 40,000 pixels high. A capture that size can briefly use over 1 GB of memory.
- Pages that change all the time (video, animation) or react to scrolling in unusual ways can end
  early.
- A sidebar that stays in place while the page scrolls is repeated or cut.
- In long blank or repeating parts, the height is estimated from the scroll distance. In rare cases
  repeating rows, such as a table of identical lines, can be joined at the wrong row without a
  warning.
- Scrollbars that are visible during the capture are part of the picture.
- Only vertical scrolling is captured.
- Text is a single line.
- The pointer is moved briefly for every scroll and put back afterwards.
- Colours are converted to sRGB.

## How entire pages work

1. Find the main scrollable area with the Accessibility API and scroll to the top.
2. Capture, scroll by about 70% of the visible height, and wait for the page to settle.
3. Compare the new picture with the last one, row by row, to measure how far the page really moved.
   The requested distance is only a hint.
4. Join the two inside the rows that match. A sticky header or footer never matches there, so it
   appears only once. If there is no reliable match, try once more with a larger overlap, then stop.
5. Repeat until scrolling no longer changes anything.

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

| File                 | Purpose                                                |
| -------------------- | ------------------------------------------------------ |
| `src/main.rs`        | Start, menu, and the flow of each capture              |
| `src/hotkeys.rs`     | Shortcuts; change them at the top of this file         |
| `src/permissions.rs` | Permission checks and alerts                           |
| `src/target.rs`      | Finds the active window and its scrollable area        |
| `src/capture.rs`     | Takes pictures with ScreenCaptureKit                   |
| `src/page.rs`        | Scroll, wait, capture, repeat                          |
| `src/stitch.rs`      | Joins the pictures; pure Rust, no macOS dependencies   |
| `src/thumbnail.rs`   | Small version of a growing page; pure Rust             |
| `src/overlay.rs`     | Selection overlay and progress panel                   |
| `src/preview.rs`     | Preview window and its toolbar                         |
| `src/viewer.rs`      | Centring, map and warning strip of the preview         |
| `src/welcome.rs`     | Permissions and shortcuts window                       |
| `src/sheet.rs`       | Shared layout of the welcome window and the settings   |
| `src/look.rs`        | Colours, symbol and shared pieces of the interface     |
| `src/marks.rs`       | What can be drawn, undo, and painting it               |
| `src/drawing.rs`     | Drawing on a picture with the pointer and keyboard     |
| `src/settings.rs`    | Settings and their window                              |
| `src/export.rs`      | PNG, PDF and the clipboard                             |
| `src/threads.rs`     | Moves work between the main thread and workers         |

The app icon is drawn in `assets/icon.svg`. Run `assets/make-icon.sh` after changing it.

## License

[MIT](LICENSE)

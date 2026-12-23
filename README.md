# Jhotpot

A very small macOS menu bar app for screenshots, written in Rust with Apple's own frameworks.

| Menu item            | Shortcut    | What it does                                              |
| -------------------- | ----------- | --------------------------------------------------------- |
| Capture Entire Page  | Shift+Cmd+1 | Scrolls the active window from top to bottom and joins it |
| Capture Visible Part | Shift+Cmd+2 | Captures the active window once                           |
| Capture Selection    | Shift+Cmd+6 | Captures a rectangle that you drag                        |

Every capture opens in a preview window: Copy (Cmd+C), Save PNG (Cmd+S), Save PDF, Close (Esc).
PDFs are split into A4 pages, cut between lines of text where possible.

While an entire page is captured, a small panel shows the progress. Press Stop or Esc to end early
and keep what was captured. Leave the window alone until it is done.

Jhotpot does not use the network.

## Build and run

You need macOS 14 or later, [Rust](https://rustup.rs) and the Xcode Command Line Tools
(`xcode-select --install`).

```sh
./build.sh
open dist/Jhotpot.app
```

To sign with your own certificate: `SIGN_IDENTITY="Apple Development: …" ./build.sh`

Tests: `cargo test`

## Permissions

macOS asks for these when they are first needed. They are under System Settings > Privacy & Security.

- **Screen & System Audio Recording**, for every capture. Quit and reopen Jhotpot after turning it on.
- **Accessibility**, only for entire pages, to find the scrollable area and scroll it.

Without `SIGN_IDENTITY` the app is signed ad hoc. macOS then sees every rebuild as a different app and
can ask for the permissions again, even though the switches still look on. If that happens, reset them
and grant them again:

```sh
tccutil reset ScreenCapture com.jhotpot.app
tccutil reset Accessibility com.jhotpot.app
```

## Limitations

- Entire pages stop at 40,000 pixels high. A capture that size can use over 1 GB of memory for a
  moment.
- A page can only be joined where its content overlaps. Pages that change all the time (video,
  animation) or that react to scrolling in unusual ways can end early. The preview then says so and
  shows the part that is correct.
- A sidebar that stays in place while the page scrolls is repeated or cut. The preview mentions it.
- In long blank or perfectly repeating parts, the height is based on the scroll distance. The preview
  mentions this too.
- Scrollbars that are visible during the capture are part of the picture.
- Only vertical scrolling is captured.
- The mouse pointer is moved briefly for every scroll and put back afterwards.
- Colours are converted to sRGB.

## Code

| File                 | Purpose                                                       |
| -------------------- | ------------------------------------------------------------- |
| `src/main.rs`        | Start, menu, and the flow of each capture                     |
| `src/hotkeys.rs`     | Shortcuts (change them at the top of this file)               |
| `src/permissions.rs` | Permission checks and alerts                                  |
| `src/target.rs`      | Finds the active window and its scrollable area               |
| `src/capture.rs`     | ScreenCaptureKit                                              |
| `src/page.rs`        | Scroll, wait, capture, repeat                                 |
| `src/stitch.rs`      | Joins the frames; pure Rust without macOS dependencies        |
| `src/overlay.rs`     | Selection overlay and progress panel                          |
| `src/preview.rs`     | Preview window                                                |
| `src/export.rs`      | PNG and PDF                                                   |

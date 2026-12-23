//! Moving work between the main thread, which owns all AppKit objects, and worker threads.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2_app_kit::NSApplication;

/// Runs `f` on the main thread, after the current event.
pub fn on_main(f: impl FnOnce(MainThreadMarker) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        f(MainThreadMarker::new().expect("the main queue runs on the main thread"));
    });
}

pub fn run_in_background(f: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || objc2::rc::autoreleasepool(|_| f()));
}

/// Runs `f` on the main thread once, after a delay.
pub fn later(delay: Duration, f: impl FnOnce(MainThreadMarker) + Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        on_main(f);
    });
}

/// Exports that are not finished yet.
static WORK: AtomicUsize = AtomicUsize::new(0);
/// The user chose to quit, which has to wait for them.
static QUITTING: AtomicBool = AtomicBool::new(false);

/// An export in progress. The app does not quit before it is over.
pub struct Work(());

impl Work {
    pub fn start() -> Self {
        WORK.fetch_add(1, Ordering::Relaxed);
        Self(())
    }

    /// Quits now if that was waiting for this. If the export failed, the app stays, because the
    /// user still needs the picture.
    pub fn finish(self, mtm: MainThreadMarker, succeeded: bool) {
        let left = WORK.fetch_sub(1, Ordering::Relaxed) - 1;
        if (left == 0 || !succeeded) && QUITTING.swap(false, Ordering::Relaxed) {
            NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(succeeded);
        }
    }
}

/// Whether quitting has to wait. If so, [`Work::finish`] continues it.
pub fn quit_must_wait() -> bool {
    let wait = WORK.load(Ordering::Relaxed) > 0;
    QUITTING.store(wait, Ordering::Relaxed);
    wait
}

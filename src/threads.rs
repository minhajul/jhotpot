//! Moving work between the main thread, which owns all AppKit objects, and worker threads.

use std::time::Duration;

use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;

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

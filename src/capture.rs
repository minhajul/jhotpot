//! ScreenCaptureKit screenshots and conversion between `CGImage` and raw frames.
//!
//! ScreenCaptureKit answers on its own queue. The functions here block until it has, so they must
//! be called from a worker thread.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{AnyThread, RefEncode, sel};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapInfo, CGBlendMode, CGColorRenderingIntent, CGColorSpace,
    CGContext, CGDataProvider, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo, kCGColorSpaceSRGB,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCScreenshotManager, SCShareableContent, SCStreamConfiguration,
    SCStreamErrorCode, SCWindow,
};

use crate::stitch::Frame;

const TIMEOUT: Duration = Duration::from_secs(10);

pub enum CaptureError {
    NotPermitted,
    Failed(String),
}

impl From<&str> for CaptureError {
    fn from(message: &str) -> Self {
        Self::Failed(message.into())
    }
}

/// A finished capture, with the number of pixels per point it was taken at.
pub struct Shot {
    pub frame: Arc<Frame>,
    pub scale: f64,
    /// A warning that part of the picture may be missing or wrong.
    pub note: Option<String>,
    /// Something good to know about a picture that is fine. A few words.
    pub remark: Option<&'static str>,
    /// A small version of a tall capture, to find the way in it.
    pub map: Option<Arc<Frame>>,
}

/// Region of an image in pixels, from the top left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl PixelRect {
    /// The nearest whole pixels to an area in points, in a picture of `width` by `height` pixels.
    pub fn nearest(area: CGRect, scale: f64, width: usize, height: usize) -> Self {
        let pixel = |v: f64, limit: usize| (v * scale).round().clamp(0.0, limit as f64) as usize;
        let (x, y) = (pixel(area.min().x, width), pixel(area.min().y, height));
        Self {
            x,
            y,
            width: pixel(area.max().x, width) - x,
            height: pixel(area.max().y, height) - y,
        }
    }

    pub fn to_points(self, scale: f64) -> CGRect {
        let point = |v: usize| v as f64 / scale;
        CGRect::new(
            CGPoint::new(point(self.x), point(self.y)),
            CGSize::new(point(self.width), point(self.height)),
        )
    }
}

/// Moves a retained object from the callback queue to the waiting thread.
struct Handoff<T>(T);
// SAFETY: the callback gives up its only reference when sending, so the object is never used from
// two threads at once, and the ScreenCaptureKit and CoreGraphics objects sent are immutable.
unsafe impl<T> Send for Handoff<T> {}

/// Runs an API that reports to a completion handler and waits for its result.
fn wait_for<T: RefEncode + 'static, R: 'static>(
    start: impl FnOnce(&DynBlock<dyn Fn(*mut T, *mut NSError)>),
    retain: fn(*mut T) -> Option<R>,
) -> Result<R, CaptureError> {
    let (sender, receiver) = mpsc::channel();
    let handler = RcBlock::new(move |value: *mut T, error: *mut NSError| {
        let result = retain(value).ok_or_else(|| {
            // SAFETY: the error is null or valid during the callback.
            match unsafe { error.as_ref() } {
                Some(e) if e.code() == SCStreamErrorCode::UserDeclined.0 => {
                    CaptureError::NotPermitted
                }
                Some(e) => CaptureError::Failed(e.localizedDescription().to_string()),
                None => "macOS returned no image.".into(),
            }
        });
        // The receiver is gone if we timed out; then the result is simply dropped.
        let _ = sender.send(Handoff(result));
    });
    start(&handler);
    match receiver.recv_timeout(TIMEOUT) {
        Ok(Handoff(result)) => result,
        Err(_) => Err("macOS did not respond in time.".into()),
    }
}

fn shareable_content() -> Result<Retained<SCShareableContent>, CaptureError> {
    wait_for(
        // SAFETY: the handler matches the documented signature and is copied by the callee.
        |handler| unsafe {
            SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(false, false, handler)
        },
        // SAFETY: the pointer is null or a valid object during the callback.
        |content| unsafe { Retained::retain(content) },
    )
}

/// Takes screenshots of a fixed target.
pub struct Camera {
    filter: Retained<SCContentFilter>,
    config: Retained<SCStreamConfiguration>,
    pub scale: f64,
    pub width: usize,
    pub height: usize,
}

impl Camera {
    fn new(
        filter: Retained<SCContentFilter>,
        source: Option<CGRect>,
    ) -> Result<Self, CaptureError> {
        // SAFETY: property access on objects owned by this thread. The colour space name is a
        // constant string.
        unsafe {
            let scale = filter.pointPixelScale() as f64;
            let size = source.unwrap_or_else(|| filter.contentRect()).size;
            let width = (size.width * scale).round() as usize;
            let height = (size.height * scale).round() as usize;
            if width == 0 || height == 0 {
                return Err("There is nothing to capture there.".into());
            }
            let config = SCStreamConfiguration::new();
            config.setWidth(width);
            config.setHeight(height);
            config.setShowsCursor(false);
            config.setIgnoreShadowsSingleWindow(true);
            config.setColorSpaceName(kCGColorSpaceSRGB);
            if let Some(source) = source {
                config.setSourceRect(source);
            }
            Ok(Self {
                filter,
                config,
                scale,
                width,
                height,
            })
        }
    }

    /// One window, even if others cover it.
    pub fn window(id: u32) -> Result<Self, CaptureError> {
        let content = shareable_content()?;
        // SAFETY: plain property access; the initializer takes a valid window.
        unsafe {
            let window = content
                .windows()
                .iter()
                .find(|w| w.windowID() == id)
                .ok_or("The window is no longer there.")?;
            let filter = SCContentFilter::initWithDesktopIndependentWindow(
                SCContentFilter::alloc(),
                &window,
            );
            Self::new(filter, None)
        }
    }

    /// Leaves tooltips, menus and popovers out of the picture (macOS 14.2 and later).
    pub fn without_child_windows(self) -> Self {
        if self
            .config
            .respondsToSelector(sel!(setIncludeChildWindows:))
        {
            // SAFETY: the method exists, as just checked.
            unsafe { self.config.setIncludeChildWindows(false) };
        }
        self
    }

    /// Part of a display in points from its top left, without any Jhotpot window.
    pub fn display(id: u32, rect: CGRect) -> Result<Self, CaptureError> {
        let content = shareable_content()?;
        let own_pid = std::process::id() as i32;
        // SAFETY: plain property access; the initializers take valid objects.
        unsafe {
            let display = content
                .displays()
                .iter()
                .find(|d| d.displayID() == id)
                .ok_or("The display is no longer there.")?;
            let own_app = content
                .applications()
                .iter()
                .find(|a| a.processID() == own_pid);
            let no_windows = NSArray::<SCWindow>::new();
            let filter = match own_app {
                Some(app) => {
                    SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                        SCContentFilter::alloc(),
                        &display,
                        &NSArray::from_retained_slice(&[app]),
                        &no_windows,
                    )
                }
                // Not listed means that we have no windows.
                None => SCContentFilter::initWithDisplay_excludingWindows(
                    SCContentFilter::alloc(),
                    &display,
                    &no_windows,
                ),
            };
            // Whole pixels only, or macOS would resample the image.
            let scale = filter.pointPixelScale() as f64;
            let snap = |v: f64| (v * scale).round() / scale;
            let (min, max) = (rect.min(), rect.max());
            let origin = CGPoint::new(snap(min.x), snap(min.y));
            let size = CGSize::new(snap(max.x) - origin.x, snap(max.y) - origin.y);
            Self::new(filter, Some(CGRect::new(origin, size)))
        }
    }

    pub fn take(&self, crop: Option<PixelRect>) -> Result<Frame, CaptureError> {
        objc2::rc::autoreleasepool(|_| {
            let image = wait_for(
                // SAFETY: the handler matches the documented signature and is copied.
                |handler| unsafe {
                    SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                        &self.filter,
                        &self.config,
                        Some(handler),
                    )
                },
                // SAFETY: the pointer is null or a valid image during the callback.
                |image: *mut CGImage| {
                    NonNull::new(image).map(|image| unsafe { CFRetained::retain(image) })
                },
            )?;
            to_frame(&image, crop)
        })
    }

    pub fn shot(&self) -> Result<Shot, CaptureError> {
        Ok(Shot {
            frame: Arc::new(self.take(None)?),
            scale: self.scale,
            note: None,
            remark: None,
            map: None,
        })
    }
}

/// BGRA in memory, which is what `Frame` uses.
const BITMAP_INFO: u32 =
    CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;

fn srgb() -> Option<CFRetained<CGColorSpace>> {
    // SAFETY: the name is a constant string.
    CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
}

/// A context that draws into `data`, the pixels of a frame. Must not outlive `data`.
pub fn bitmap_context(
    data: &mut [u8],
    width: usize,
    height: usize,
) -> Option<CFRetained<CGContext>> {
    assert_eq!(data.len(), width * height * 4);
    // SAFETY: `data` holds `height` rows of `width * 4` bytes, as just checked. Both callers drop
    // the context before they use `data` again.
    unsafe {
        CGBitmapContextCreate(
            data.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            srgb().as_deref(),
            BITMAP_INFO,
        )
    }
}

/// The pixels of an image, or of a part of it.
pub fn to_frame(image: &CGImage, crop: Option<PixelRect>) -> Result<Frame, CaptureError> {
    let cropped = crop.and_then(|c| {
        let origin = CGPoint::new(c.x as f64, c.y as f64);
        let size = CGSize::new(c.width as f64, c.height as f64);
        CGImage::with_image_in_rect(Some(image), CGRect::new(origin, size))
    });
    let image = match (&cropped, crop) {
        (Some(cropped), _) => &**cropped,
        (None, Some(_)) => return Err("The page area is outside the window.".into()),
        (None, None) => image,
    };
    let (width, height) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    let mut data = vec![0u8; width * height * 4];
    {
        let context = bitmap_context(&mut data, width, height)
            .ok_or("There is not enough memory for the image.")?;
        CGContext::set_blend_mode(Some(&context), CGBlendMode::Copy);
        let size = CGSize::new(width as f64, height as f64);
        CGContext::draw_image(
            Some(&context),
            CGRect::new(CGPoint::ZERO, size),
            Some(image),
        );
    }
    Ok(Frame {
        width,
        height,
        data,
    })
}

unsafe extern "C-unwind" fn release_frame(info: *mut c_void, _: NonNull<c_void>, _: usize) {
    // SAFETY: `info` is the pointer from `Arc::into_raw` in `to_image`, released exactly once.
    drop(unsafe { Arc::from_raw(info.cast::<Frame>()) });
}

/// Wraps `rows` rows starting at `y` in a `CGImage` that shares the frame's memory.
pub fn to_image(frame: &Arc<Frame>, y: usize, rows: usize) -> Option<CFRetained<CGImage>> {
    let stride = frame.width * 4;
    let bytes = frame.data.get(y * stride..(y + rows) * stride)?;
    let info = Arc::into_raw(frame.clone());
    // SAFETY: the provider keeps the frame alive through `info`, frames are never modified once
    // they are in an `Arc`, and the layout passed matches `bytes`.
    unsafe {
        let provider = CGDataProvider::with_data(
            info.cast_mut().cast(),
            bytes.as_ptr().cast(),
            bytes.len(),
            Some(release_frame),
        );
        let Some(provider) = provider else {
            drop(Arc::from_raw(info));
            return None;
        };
        CGImage::new(
            frame.width,
            rows,
            8,
            32,
            stride,
            srgb().as_deref(),
            CGBitmapInfo(BITMAP_INFO),
            Some(&provider),
            ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Arc<Frame> {
        let (width, height) = (7, 5);
        let data = (0..width * height)
            .flat_map(|i| [i as u8 * 3, 255 - i as u8, i as u8, 255])
            .collect();
        Arc::new(Frame {
            width,
            height,
            data,
        })
    }

    #[test]
    fn pixels_and_points_fit_together() {
        let area = CGRect::new(CGPoint::new(10.2, 5.4), CGSize::new(20.1, 500.0));
        let pixels = PixelRect::nearest(area, 2.0, 300, 200);
        let expected = PixelRect {
            x: 20,
            y: 11,
            width: 41,
            height: 189,
        };
        assert_eq!(pixels, expected);
        assert_eq!(
            PixelRect::nearest(pixels.to_points(2.0), 2.0, 300, 200),
            expected
        );
        let outside = CGRect::new(CGPoint::new(-9.0, -9.0), CGSize::new(5.0, 5.0));
        assert_eq!(PixelRect::nearest(outside, 2.0, 300, 200).width, 0);
    }

    #[test]
    fn image_round_trip_keeps_every_pixel() {
        let frame = sample();
        let image = to_image(&frame, 0, 5).unwrap();
        let back = to_frame(&image, None).ok().unwrap();
        assert_eq!(back.data, frame.data);
        drop(image);
        assert_eq!(Arc::strong_count(&frame), 1);
    }

    #[test]
    fn crops_and_slices_count_rows_from_the_top() {
        let frame = sample();
        let slice = to_frame(&to_image(&frame, 2, 2).unwrap(), None)
            .ok()
            .unwrap();
        assert_eq!(slice.data, frame.data[2 * 28..4 * 28]);
        let crop = PixelRect {
            x: 1,
            y: 3,
            width: 2,
            height: 1,
        };
        let cropped = to_frame(&to_image(&frame, 0, 5).unwrap(), Some(crop))
            .ok()
            .unwrap();
        assert_eq!(cropped.data, frame.row(3)[4..12]);
    }
}

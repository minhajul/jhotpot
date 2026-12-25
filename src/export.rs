//! PNG and PDF output using ImageIO and CoreGraphics.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeString};
use objc2_core_foundation::{
    CFDictionary, CFMutableData, CFNumber, CFRetained, CFString, CFType, CFURL, CGPoint, CGRect,
    CGSize,
};
use objc2_core_graphics::{
    CGContext, CGDataConsumer, CGPDFContextBeginPage, CGPDFContextClose, CGPDFContextCreate,
    CGPDFContextEndPage,
};
use objc2_foundation::{NSData, NSDate, NSDateFormatter, NSLocale, NSString, ns_string};
use objc2_image_io::{
    CGImageDestination, kCGImagePropertyDPIHeight, kCGImagePropertyDPIWidth,
    kCGImagePropertyPNGDictionary, kCGImagePropertyPNGSoftware,
};

use crate::capture::to_image;
use crate::library::CREATOR;
use crate::page::SCROLLBAR;
use crate::stitch::Frame;

/// How a PDF is split into pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paper {
    A4,
    Letter,
    /// Everything on one page.
    Long,
}

impl Paper {
    /// Page size in PDF points for a picture of the given proportions.
    fn size(self, frame: &Frame) -> CGSize {
        /// The largest side that PDF readers have to support.
        const LIMIT: f64 = 14_400.0;
        match self {
            Self::A4 => CGSize::new(595.276, 841.89),
            Self::Letter => CGSize::new(612.0, 792.0),
            Self::Long => {
                let proportion = frame.height as f64 / frame.width as f64;
                let width = (LIMIT / proportion).min(595.276);
                CGSize::new(width, width * proportion)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Png,
    Pdf(Paper),
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Pdf(_) => "pdf",
        }
    }
}

pub fn save(frame: &Arc<Frame>, scale: f64, format: Format, path: &Path) -> Result<(), String> {
    match format {
        Format::Png => {
            let url = CFURL::from_file_path(path).ok_or("The file name is not valid.")?;
            let kind = CFString::from_static_str("public.png");
            // SAFETY: a valid URL and type, and no options.
            let destination = unsafe { CGImageDestination::with_url(&url, &kind, 1, None) };
            write_png(frame, scale, destination)
        }
        Format::Pdf(paper) => {
            // CoreGraphics does not report errors when it writes a file, so do that here.
            let data = pdf_data(frame, scale, paper)?;
            std::fs::write(path, data).map_err(|error| {
                // Half a file is of no use.
                let _ = std::fs::remove_file(path);
                error.to_string()
            })
        }
    }
}

/// Saves without asking or replacing anything. Returns the path, which has a number if necessary.
fn save_new(
    frame: &Arc<Frame>,
    scale: f64,
    format: Format,
    folder: &Path,
    name: &str,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let path = free_path(folder, name, format.extension());
    save(frame, scale, format, &path)?;
    Ok(path)
}

/// Saves without asking, under the default name. Returns the file name.
pub fn save_to_folder(
    frame: &Arc<Frame>,
    scale: f64,
    format: Format,
    folder: &Path,
) -> Result<String, String> {
    let path = save_new(frame, scale, format, folder, &default_name())?;
    crate::library::remember_folder(&path);
    Ok(file_name(&path))
}

/// Where files are for captures that are dragged to other apps without being saved. These read them
/// when they like, so nobody knows when they are done.
fn drag_folder() -> PathBuf {
    // Tests must not remove what the real app has there.
    let name = if cfg!(test) {
        "jhotpot-test.drag"
    } else {
        "com.jhotpot.app.drag"
    };
    std::env::temp_dir().join(name)
}

/// Removes files for dragging that are older than `age`.
pub fn tidy_drag_folder(age: Duration) {
    let files = std::fs::read_dir(drag_folder())
        .into_iter()
        .flatten()
        .flatten();
    for file in files {
        let modified = file.metadata().and_then(|data| data.modified());
        if modified.is_ok_and(|time| time.elapsed().is_ok_and(|passed| passed >= age)) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

/// Writes a PNG to drag to another app. Returns its path.
pub fn save_for_drag(frame: &Arc<Frame>, scale: f64, name: &str) -> Result<PathBuf, String> {
    tidy_drag_folder(Duration::from_secs(3600));
    save_new(frame, scale, Format::Png, &drag_folder(), name)
}

pub fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// A path that does not exist yet, so nothing is overwritten.
fn free_path(folder: &Path, name: &str, extension: &str) -> PathBuf {
    let first = folder.join(format!("{name}.{extension}"));
    std::iter::once(first)
        .chain((2..).map(|i| folder.join(format!("{name} {i}.{extension}"))))
        .find(|path| !path.exists())
        .expect("the numbers do not run out")
}

/// For example `Jhotpot 2026-12-23 at 11.47.00`.
pub fn default_name() -> String {
    let formatter = NSDateFormatter::new();
    // A fixed locale, so the digits and calendar do not depend on the user's settings.
    formatter.setLocale(Some(&NSLocale::localeWithLocaleIdentifier(ns_string!(
        "en_US_POSIX"
    ))));
    formatter.setDateFormat(Some(ns_string!("'Jhotpot' yyyy-MM-dd 'at' HH.mm.ss")));
    formatter.stringFromDate(&NSDate::now()).to_string()
}

/// Puts PNG data on the clipboard. Call it on the main thread.
pub fn copy_to_clipboard(data: Vec<u8>) -> Result<(), String> {
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    // SAFETY: the type is a constant string.
    let kind = unsafe { NSPasteboardTypePNG };
    pasteboard
        .setData_forType(Some(&NSData::from_vec(data)), kind)
        .then_some(())
        .ok_or("The clipboard did not accept the image.".into())
}

pub fn copy_text(text: &str) -> Result<(), String> {
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    // SAFETY: the type is a constant string.
    let kind = unsafe { NSPasteboardTypeString };
    pasteboard
        .setString_forType(&NSString::from_str(text), kind)
        .then_some(())
        .ok_or("The clipboard did not accept the text.".into())
}

/// The whole image as PNG data, for the clipboard.
pub fn png_data(frame: &Arc<Frame>, scale: f64) -> Result<Vec<u8>, String> {
    let data = CFMutableData::new(None, 0).ok_or("There is not enough memory.")?;
    let kind = CFString::from_static_str("public.png");
    // SAFETY: valid data and type, and no options.
    let destination = unsafe { CGImageDestination::with_data(&data, &kind, 1, None) };
    write_png(frame, scale, destination)?;
    Ok(data.to_vec())
}

fn write_png(
    frame: &Arc<Frame>,
    scale: f64,
    destination: Option<CFRetained<CGImageDestination>>,
) -> Result<(), String> {
    let destination = destination.ok_or("The file could not be created.")?;
    let image = to_image(frame, 0, frame.height).ok_or("There is not enough memory.")?;
    // The resolution makes a Retina capture open at its real size.
    let dpi = CFNumber::new_f64(72.0 * scale);
    let creator = CFString::from_static_str(CREATOR);
    // SAFETY: the keys are constant strings, and the values have the documented types. The image is
    // valid.
    let written = unsafe {
        // Tells `library` that it is one of ours.
        let png = CFDictionary::from_slices(&[kCGImagePropertyPNGSoftware], &[&*creator]);
        let keys = [
            kCGImagePropertyDPIWidth,
            kCGImagePropertyDPIHeight,
            kCGImagePropertyPNGDictionary,
        ];
        let values: [&CFType; 3] = [&dpi, &dpi, png.as_opaque()];
        let properties = CFDictionary::from_slices(&keys, &values);
        destination.add_image(&image, Some(properties.as_opaque()));
        destination.finalize()
    };
    written
        .then_some(())
        .ok_or("The PNG could not be written.".into())
}

fn pdf_data(frame: &Arc<Frame>, scale: f64, paper: Paper) -> Result<Vec<u8>, String> {
    let data = CFMutableData::new(None, 0).ok_or("There is not enough memory.")?;
    let consumer = CGDataConsumer::with_cf_data(Some(&data));
    let page = paper.size(frame);
    let media_box = CGRect::new(CGPoint::ZERO, page);
    // SAFETY: the rectangle is valid for the call.
    let context = unsafe { CGPDFContextCreate(consumer.as_deref(), &media_box, None) }
        .ok_or("The PDF could not be created.")?;
    let points_per_pixel = page.width / frame.width as f64;
    let rows_per_page = match paper {
        Paper::Long => frame.height,
        _ => (page.height / points_per_pixel) as usize,
    };
    let mut result = Ok(());
    for rows in split_pages(frame, rows_per_page, (SCROLLBAR * scale) as usize) {
        let Some(image) = to_image(frame, rows.start, rows.len()) else {
            result = Err("There is not enough memory.".into());
            break;
        };
        let height = rows.len() as f64 * points_per_pixel;
        let origin = CGPoint::new(0.0, page.height - height);
        // SAFETY: the context is a PDF context, and begin and end are balanced.
        unsafe { CGPDFContextBeginPage(Some(&context), None) };
        CGContext::draw_image(
            Some(&context),
            CGRect::new(origin, CGSize::new(page.width, height)),
            Some(&image),
        );
        CGPDFContextEndPage(Some(&context));
    }
    CGPDFContextClose(Some(&context));
    result.map(|()| data.to_vec())
}

/// Splits the image into pages of at most `page` rows. Each cut goes through the lowest run of
/// plain rows in the last quarter of the page, or at the full height if there is none.
pub fn split_pages(frame: &Frame, page: usize, scrollbar: usize) -> Vec<Range<usize>> {
    let page = page.max(4);
    let mut pages = Vec::new();
    let mut start = 0;
    while frame.height - start > page {
        let limit = start + page;
        let lowest = limit - page / 4;
        let cut = (lowest..limit)
            .rev()
            .find(|&y| is_plain(frame, y, scrollbar))
            .map_or(limit, |bottom| {
                let top = (lowest..bottom)
                    .rev()
                    .take_while(|&y| is_plain(frame, y, scrollbar))
                    .last()
                    .unwrap_or(bottom);
                (top + bottom).div_ceil(2)
            });
        pages.push(start..cut);
        start = cut;
    }
    pages.push(start..frame.height);
    pages
}

/// Whether a row has a single colour, not counting the scrollbar.
fn is_plain(frame: &Frame, y: usize, scrollbar: usize) -> bool {
    let width = frame.usable_width(scrollbar);
    let row = &frame.row(y)[..width * 4];
    row.as_chunks::<4>()
        .0
        .iter()
        .all(|p| (0..3).all(|i| p[i].abs_diff(row[i]) <= 6))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// White, with a dark dotted line of text-like rows wherever `text` says so.
    fn page(width: usize, height: usize, text: impl Fn(usize) -> bool) -> Arc<Frame> {
        let mut data = vec![255; width * height * 4];
        for y in (0..height).filter(|&y| text(y)) {
            for x in (0..width / 2).step_by(3) {
                data[(y * width + x) * 4..][..3].fill(20);
            }
        }
        Arc::new(Frame {
            width,
            height,
            data,
        })
    }

    fn assert_covers(pages: &[Range<usize>], height: usize, page: usize) {
        assert_eq!(pages[0].start, 0);
        assert_eq!(pages.last().unwrap().end, height);
        assert!(pages.windows(2).all(|w| w[0].end == w[1].start));
        assert!(pages.iter().all(|p| !p.is_empty() && p.len() <= page));
    }

    #[test]
    fn pages_are_cut_between_lines_of_text() {
        let text = |y: usize| y % 20 < 14;
        let frame = page(100, 1000, text);
        let pages = split_pages(&frame, 141, 8);
        assert_covers(&pages, 1000, 141);
        for p in &pages[..pages.len() - 1] {
            assert!(!text(p.end) && !text(p.end - 1), "cut at {}", p.end);
        }
    }

    #[test]
    fn pages_without_plain_rows_are_cut_at_full_height() {
        let pages = split_pages(&page(100, 300, |_| true), 141, 8);
        assert_eq!(pages, [0..141, 141..282, 282..300]);
    }

    #[test]
    fn short_image_is_one_page() {
        let pages = split_pages(&page(100, 141, |_| true), 141, 8);
        assert_eq!(pages.len(), 1);
        assert_covers(&pages, 141, 141);
    }

    #[test]
    fn writes_png_and_pdf_files() {
        let frame = page(200, 900, |y| y % 20 < 10);
        let directory = std::env::temp_dir().join(format!("jhotpot-test-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        for (format, magic) in [
            (Format::Png, &b"\x89PNG"[..]),
            (Format::Pdf(Paper::A4), &b"%PDF"[..]),
        ] {
            let path = directory.join("out").with_extension(format.extension());
            save(&frame, 2.0, format, &path).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert!(bytes.starts_with(magic));
        }
        assert!(png_data(&frame, 2.0).unwrap().starts_with(b"\x89PNG"));
        let missing = directory.join("missing/out.png");
        for format in [Format::Png, Format::Pdf(Paper::A4)] {
            assert!(save(&frame, 2.0, format, &missing).is_err());
        }

        // Saving twice in the same second must not replace the first file.
        let first = save_to_folder(&frame, 2.0, Format::Png, &directory.join("new")).unwrap();
        let second = save_to_folder(&frame, 2.0, Format::Png, &directory.join("new")).unwrap();
        assert_ne!(first, second);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn files_for_dragging_do_not_stay() {
        let frame = page(60, 40, |_| false);
        let path = save_for_drag(&frame, 2.0, "drag test").unwrap();
        assert!(path.is_file());
        tidy_drag_folder(Duration::from_secs(60));
        assert!(path.is_file());
        tidy_drag_folder(Duration::ZERO);
        assert!(!path.exists());
    }

    #[test]
    fn free_path_counts_up() {
        let directory = std::env::temp_dir().join(format!("jhotpot-free-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        assert_eq!(free_path(&directory, "a", "png"), directory.join("a.png"));
        std::fs::write(directory.join("a.png"), "").unwrap();
        std::fs::write(directory.join("a 2.png"), "").unwrap();
        assert_eq!(free_path(&directory, "a", "png"), directory.join("a 3.png"));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn long_page_keeps_the_proportions_within_the_limit() {
        let size = Paper::Long.size(&page(100, 1000, |_| false));
        assert!((size.height / size.width - 10.0).abs() < 1e-6);
        assert_eq!(size.width, 595.276);
        let size = Paper::Long.size(&page(100, 10_000, |_| false));
        assert!((size.height / size.width - 100.0).abs() < 1e-6);
        assert!(size.height <= 14_400.0 + 1e-6);
    }

    #[test]
    fn default_name_has_the_documented_shape() {
        let name = default_name();
        let shape: String = name
            .chars()
            .map(|c| if c.is_ascii_digit() { '0' } else { c })
            .collect();
        assert_eq!(shape, "Jhotpot 0000-00-00 at 00.00.00");
    }
}

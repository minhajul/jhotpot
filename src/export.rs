//! PNG and PDF output using ImageIO and CoreGraphics.

use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use objc2_core_foundation::{
    CFDictionary, CFMutableData, CFNumber, CFRetained, CFString, CFURL, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGContext, CGPDFContextBeginPage, CGPDFContextClose, CGPDFContextCreateWithURL,
    CGPDFContextEndPage,
};
use objc2_image_io::{CGImageDestination, kCGImagePropertyDPIHeight, kCGImagePropertyDPIWidth};

use crate::capture::to_image;
use crate::page::SCROLLBAR;
use crate::stitch::Frame;

/// A4 in PDF points.
const PAGE: CGSize = CGSize::new(595.276, 841.89);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Png,
    Pdf,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Pdf => "pdf",
        }
    }
}

pub fn save(frame: &Arc<Frame>, scale: f64, format: Format, path: &Path) -> Result<(), String> {
    let url = CFURL::from_file_path(path).ok_or("The file name is not valid.")?;
    match format {
        Format::Png => {
            let kind = CFString::from_static_str("public.png");
            // SAFETY: a valid URL and type, and no options.
            let destination = unsafe { CGImageDestination::with_url(&url, &kind, 1, None) };
            write_png(frame, scale, destination)
        }
        Format::Pdf => write_pdf(frame, scale, &url),
    }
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
    // SAFETY: the keys are constant strings and take numbers. The image is valid.
    let written = unsafe {
        let properties = CFDictionary::from_slices(
            &[kCGImagePropertyDPIWidth, kCGImagePropertyDPIHeight],
            &[&*dpi, &*dpi],
        );
        destination.add_image(&image, Some(properties.as_opaque()));
        destination.finalize()
    };
    written
        .then_some(())
        .ok_or("The PNG could not be written.".into())
}

fn write_pdf(frame: &Arc<Frame>, scale: f64, url: &CFURL) -> Result<(), String> {
    let media_box = CGRect::new(CGPoint::ZERO, PAGE);
    // SAFETY: the rectangle is valid for the call.
    let context = unsafe { CGPDFContextCreateWithURL(Some(url), &media_box, None) }
        .ok_or("The file could not be created.")?;
    let points_per_pixel = PAGE.width / frame.width as f64;
    let rows_per_page = (PAGE.height / points_per_pixel) as usize;
    let mut result = Ok(());
    for rows in split_pages(frame, rows_per_page, (SCROLLBAR * scale) as usize) {
        let Some(image) = to_image(frame, rows.start, rows.len()) else {
            result = Err("There is not enough memory.".into());
            break;
        };
        let height = rows.len() as f64 * points_per_pixel;
        let origin = CGPoint::new(0.0, PAGE.height - height);
        // SAFETY: the context is a PDF context, and begin and end are balanced.
        unsafe { CGPDFContextBeginPage(Some(&context), None) };
        CGContext::draw_image(
            Some(&context),
            CGRect::new(origin, CGSize::new(PAGE.width, height)),
            Some(&image),
        );
        CGPDFContextEndPage(Some(&context));
    }
    CGPDFContextClose(Some(&context));
    result
}

/// Splits the image into pages of at most `page` rows. Each cut goes through the lowest run of
/// plain rows in the last quarter of the page, or at the full height if there is none.
fn split_pages(frame: &Frame, page: usize, scrollbar: usize) -> Vec<Range<usize>> {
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
        for (format, magic) in [(Format::Png, &b"\x89PNG"[..]), (Format::Pdf, &b"%PDF"[..])] {
            let path = directory.join("out").with_extension(format.extension());
            save(&frame, 2.0, format, &path).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert!(bytes.starts_with(magic));
        }
        assert!(png_data(&frame, 2.0).unwrap().starts_with(b"\x89PNG"));
        let missing = directory.join("missing/out.png");
        assert!(save(&frame, 2.0, Format::Png, &missing).is_err());
        std::fs::remove_dir_all(&directory).unwrap();
    }
}

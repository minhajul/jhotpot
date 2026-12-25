//! Reads the text in a picture. macOS does the work, on this Mac.

use std::sync::Arc;

use objc2::AllocAnyThread;
use objc2::rc::autoreleasepool;
use objc2_foundation::{NSArray, NSDictionary};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRequest, VNRequestTextRecognitionLevel,
};

use crate::capture::to_image;
use crate::export::split_pages;
use crate::stitch::Frame;

/// A piece of text and its place, in pixels from the top left.
#[derive(Clone, Debug)]
struct Piece {
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
    text: String,
}

/// The text in a picture, line by line. Empty if there is none. Slow, so call it from a worker
/// thread.
pub fn read(picture: &Arc<Frame>) -> Result<String, String> {
    let mut pieces = Vec::new();
    // In a picture that is much higher than wide, macOS overlooks most of the text.
    let part = (picture.width * 2 / 3).clamp(700, 2_000);
    // Cut between lines, so that none is read twice or not at all.
    for rows in split_pages(picture, part, 0) {
        autoreleasepool(|_| read_rows(picture, rows.start, rows.len(), &mut pieces))?;
    }
    Ok(join(&pieces))
}

fn read_rows(
    picture: &Arc<Frame>,
    first: usize,
    count: usize,
    pieces: &mut Vec<Piece>,
) -> Result<(), String> {
    let image = to_image(picture, first, count).ok_or("There is not enough memory.")?;
    let request = VNRecognizeTextRequest::new();
    request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
    request.setUsesLanguageCorrection(true);
    request.setAutomaticallyDetectsLanguage(true);
    // SAFETY: there are no options.
    let handler = unsafe {
        VNImageRequestHandler::initWithCGImage_options(
            VNImageRequestHandler::alloc(),
            &image,
            &NSDictionary::new(),
        )
    };
    let requests: [&VNRequest; 1] = [&request];
    handler
        .performRequests_error(&NSArray::from_slice(&requests))
        .map_err(|error| error.localizedDescription().to_string())?;
    let (width, height) = (picture.width as f64, count as f64);
    for found in request.results().iter().flatten() {
        let Some(best) = found.topCandidates(1).firstObject() else {
            continue;
        };
        // SAFETY: no preconditions. In shares of the image, from its bottom left.
        let place = unsafe { found.boundingBox() };
        let y = |v: f64| first as f64 + (1.0 - v) * height;
        pieces.push(Piece {
            left: place.min().x * width,
            right: place.max().x * width,
            top: y(place.max().y),
            bottom: y(place.min().y),
            text: best.string().to_string(),
        });
    }
    Ok(())
}

/// Joins pieces that follow each other in one line, with a tab if they are far apart like the
/// columns of a table, and leaves a line free where the picture does. The order stays, because macOS
/// reads one column after the other.
fn join(pieces: &[Piece]) -> String {
    let mut text = String::new();
    let mut last: Option<&Piece> = None;
    for piece in pieces {
        if let Some(last) = last {
            let height = last.bottom - last.top;
            let middle = (piece.top + piece.bottom) / 2.0;
            let (across, down) = (piece.left - last.right, piece.top - last.bottom);
            let same_line = last.top < middle && middle < last.bottom && across > -height;
            text.push_str(match same_line {
                true if across > 2.0 * height => "\t",
                true => " ",
                // Upwards is another column.
                false if down > 1.6 * height || down < -2.0 * height => "\n\n",
                false => "\n",
            });
        }
        text.push_str(&piece.text);
        last = Some(piece);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(text: &str, left: f64, top: f64) -> Piece {
        Piece {
            left,
            right: left + 10.0 * text.len() as f64,
            top,
            bottom: top + 20.0,
            text: text.into(),
        }
    }

    #[test]
    fn lines_come_out_as_they_are_in_the_picture() {
        let pieces = [
            piece("Hello", 0.0, 10.0),
            piece("there", 60.0, 12.0),
            piece("Next", 0.0, 34.0),
            piece("Name", 0.0, 100.0),
            piece("Price", 300.0, 99.0),
            piece("Other column", 500.0, 10.0),
        ];
        let expected = "Hello there\nNext\n\nName\tPrice\n\nOther column";
        assert_eq!(join(&pieces), expected);
        assert_eq!(join(&[]), "");
    }
}

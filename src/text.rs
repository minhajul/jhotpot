//! Reads the text in a picture. macOS does the work, on this Mac.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use objc2::AllocAnyThread;
use objc2::rc::autoreleasepool;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGContext;
use objc2_foundation::{NSArray, NSDictionary};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRequest, VNRequestTextRecognitionLevel,
};

use crate::capture::{bitmap_context, to_image};
use crate::export::split_pages;
use crate::page::SCROLLBAR;
use crate::stitch::Frame;

/// A piece of text and its place, in pixels from the top left.
struct Piece {
    place: CGRect,
    text: String,
}

/// Pieces next to each other, from left to right. Never empty.
struct Line(Vec<Piece>);

impl Line {
    fn place(&self) -> CGRect {
        self.0[0].place
    }

    fn is_beside(&self, place: CGRect) -> bool {
        let middle = place.mid().y;
        self.place().min().y < middle && middle < self.place().max().y
    }
}

/// The text in a picture, line by line. Empty if there is none. Slow, so call it from a worker
/// thread. When `stop` is set, it returns early with what it has.
pub fn read(picture: &Arc<Frame>, scale: f64, stop: &AtomicBool) -> Result<String, String> {
    if picture.width < 3 || picture.height < 3 {
        // Too small for macOS, and for any text.
        return Ok(String::new());
    }
    let mut lines = Vec::new();
    // In a picture that is much higher than wide, macOS overlooks most of the text.
    let part = (picture.width * 2 / 3).clamp(700, 2_000);
    // Cut between lines, so that none is read twice or not at all.
    for rows in split_pages(picture, part, (SCROLLBAR * scale) as usize) {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let pieces = autoreleasepool(|_| read_rows(picture, scale, rows.start, rows.len()))?;
        lines.extend(arrange(pieces));
    }
    Ok(join(&lines))
}

/// The pieces in some rows, in the order that macOS suggests.
fn read_rows(
    picture: &Arc<Frame>,
    scale: f64,
    first: usize,
    count: usize,
) -> Result<Vec<Piece>, String> {
    let image = if scale < 1.5 {
        // Not from a Retina screen, so small letters are hard to tell apart.
        enlarge(picture, first, count).and_then(|large| to_image(&large, 0, large.height))
    } else {
        to_image(picture, first, count)
    };
    let image = image.ok_or("There is not enough memory.")?;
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
    let results = request.results();
    let pieces = results.iter().flatten().filter_map(|found| {
        let text = found.topCandidates(1).firstObject()?.string().to_string();
        // SAFETY: no preconditions. In shares of the image, from its bottom left.
        let share = unsafe { found.boundingBox() };
        let top = first as f64 + (1.0 - share.max().y) * height;
        let size = CGSize::new(share.size.width * width, share.size.height * height);
        let place = CGRect::new(CGPoint::new(share.min().x * width, top), size);
        Some(Piece { place, text })
    });
    Ok(pieces.collect())
}

/// Some rows of a picture, twice as large.
fn enlarge(picture: &Arc<Frame>, first: usize, count: usize) -> Option<Arc<Frame>> {
    let image = to_image(picture, first, count)?;
    let (width, height) = (picture.width * 2, count * 2);
    let mut data = vec![0; width * height * 4];
    {
        let context = bitmap_context(&mut data, width, height)?;
        let all = CGRect::new(CGPoint::ZERO, CGSize::new(width as f64, height as f64));
        CGContext::draw_image(Some(&context), all, Some(&image));
    }
    Some(Arc::new(Frame {
        width,
        height,
        data,
    }))
}

/// Finds the lines. macOS reads one column after the other, which is right for a page but not for a
/// table, so the columns of that are put side by side.
fn arrange(pieces: Vec<Piece>) -> Vec<Line> {
    let mut columns: Vec<Vec<Line>> = Vec::new();
    for piece in pieces {
        let Some((column, last)) = columns.last_mut().and_then(|column| {
            let last = column.last()?.0.last()?.place;
            Some((column, last))
        }) else {
            columns.push(vec![Line(vec![piece])]);
            continue;
        };
        let (place, line) = (piece.place, column.last_mut());
        let after = place.min().x > last.max().x - last.size.height;
        if let Some(line) = line.filter(|line| after && line.is_beside(place)) {
            line.0.push(piece);
        } else if place.min().y < last.min().y {
            columns.push(vec![Line(vec![piece])]);
        } else {
            column.push(Line(vec![piece]));
        }
    }
    let mut result: Vec<Vec<Line>> = Vec::new();
    for column in columns {
        match result.last_mut().filter(|table| is_table(table, &column)) {
            Some(table) => put_beside(table, column),
            None => result.push(column),
        }
    }
    result.into_iter().flatten().collect()
}

/// Whether two columns belong to a table: every row of the shorter one is beside one of the other,
/// and there are only a few words in each cell. Columns of ordinary text can line up as well.
fn is_table(left: &[Line], right: &[Line]) -> bool {
    let is_short = |lines: &[Line]| {
        let cells = lines.iter().flat_map(|line| &line.0);
        let (count, letters) = cells.fold((0, 0), |(count, letters), cell| {
            (count + 1, letters + cell.text.chars().count())
        });
        letters <= 20 * count
    };
    let (less, more) = if left.len() < right.len() {
        (left, right)
    } else {
        (right, left)
    };
    less.len() >= 3
        && is_short(left)
        && is_short(right)
        && less
            .iter()
            .all(|line| more.iter().any(|other| other.is_beside(line.place())))
}

fn put_beside(table: &mut Vec<Line>, column: Vec<Line>) {
    for line in column {
        match table.iter_mut().find(|row| row.is_beside(line.place())) {
            Some(row) => row.0.extend(line.0),
            None => table.push(line),
        }
    }
    table.sort_by(|a, b| a.place().min().y.total_cmp(&b.place().min().y));
}

/// Puts a tab between pieces that are far apart, like the cells of a table, and leaves a line free
/// where the picture does.
fn join(lines: &[Line]) -> String {
    let mut text = String::new();
    let mut last: Option<CGRect> = None;
    for line in lines {
        let place = line.place();
        if let Some(last) = last {
            let height = last.size.height;
            // Upwards is another column.
            let apart = place.min().y - last.max().y > 1.6 * height || place.min().y < last.min().y;
            text.push_str(if apart { "\n\n" } else { "\n" });
        }
        for (i, piece) in line.0.iter().enumerate() {
            if i > 0 {
                let gap = piece.place.min().x - line.0[i - 1].place.max().x;
                text.push(if gap > 2.0 * place.size.height {
                    '\t'
                } else {
                    ' '
                });
            }
            text.push_str(&piece.text);
        }
        last = Some(place);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text of pieces at a position from the left and the top.
    fn read_out(pieces: &[(&str, f64, f64)]) -> String {
        let pieces = pieces.iter().map(|&(text, left, top)| {
            let size = CGSize::new(10.0 * text.len() as f64, 20.0);
            Piece {
                place: CGRect::new(CGPoint::new(left, top), size),
                text: text.into(),
            }
        });
        join(&arrange(pieces.collect()))
    }

    #[test]
    fn lines_come_out_as_they_are_in_the_picture() {
        let text = read_out(&[
            ("Hello", 0.0, 10.0),
            ("there", 60.0, 12.0),
            ("Next", 0.0, 34.0),
            ("Name", 0.0, 100.0),
            ("Price", 300.0, 99.0),
            ("Other column", 500.0, 10.0),
        ]);
        let expected = "Hello there\nNext\n\nName\tPrice\n\nOther column";
        assert_eq!(text, expected);
        assert_eq!(read_out(&[]), "");
    }

    #[test]
    fn a_table_is_read_in_rows() {
        let text = read_out(&[
            ("Product", 0.0, 0.0),
            ("Lamp", 0.0, 40.0),
            ("Desk", 0.0, 80.0),
            ("Chair", 0.0, 120.0),
            ("Price", 300.0, 1.0),
            // One cell is empty.
            ("35.50", 300.0, 41.0),
            ("80.00", 300.0, 119.0),
            ("Stock", 600.0, 0.0),
            ("8", 600.0, 40.0),
            ("2", 600.0, 82.0),
            ("14", 600.0, 121.0),
        ]);
        let expected = "Product\tPrice\tStock\nLamp\t35.50\t8\nDesk\t2\nChair\t80.00\t14";
        assert_eq!(text, expected);
    }

    #[test]
    fn columns_of_text_stay_apart() {
        let long = "a line of ordinary text that goes on";
        let left = (0..4).map(|i| (long, 0.0, 30.0 * i as f64));
        let right = (0..4).map(|i| ("and the other column of the page", 500.0, 30.0 * i as f64));
        let text = read_out(&left.chain(right).collect::<Vec<_>>());
        assert_eq!(text.lines().take(4).collect::<Vec<_>>(), [long; 4]);
        assert!(!text.contains('\t'));
        // Cards with a title and a line below it are not a table either.
        let cards = read_out(&[
            ("Free", 0.0, 0.0),
            ("For one", 0.0, 30.0),
            ("Team", 300.0, 0.0),
            ("For ten", 300.0, 30.0),
        ]);
        assert_eq!(cards, "Free\nFor one\n\nTeam\nFor ten");
    }
}

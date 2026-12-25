//! A small version of a tall picture that is built while the picture grows.
//!
//! Pure Rust, no macOS dependencies.

use crate::stitch::Frame;

pub struct Thumbnail {
    /// Source pixels per thumbnail pixel, in both directions.
    factor: usize,
    source_width: usize,
    width: usize,
    data: Vec<u8>,
}

impl Thumbnail {
    pub fn new(source_width: usize, max_width: usize) -> Self {
        let factor = source_width.div_ceil(max_width).max(1);
        Self {
            factor,
            source_width,
            width: source_width / factor,
            data: Vec::new(),
        }
    }

    /// Brings the thumbnail up to date with `pixels`, the whole source, of which the rows before
    /// `changed_from` are the same as last time.
    pub fn update(&mut self, pixels: &[u8], changed_from: usize) {
        let (stride, factor) = (self.source_width * 4, self.factor);
        let rows = pixels.len() / stride;
        let first = (changed_from / factor).min(self.data.len() / (self.width * 4));
        self.data.truncate(first * self.width * 4);
        for top in (first * factor..rows).step_by(factor) {
            let bottom = (top + factor).min(rows);
            for x in 0..self.width {
                let mut sum = [0u32; 4];
                for row in pixels[top * stride..bottom * stride].chunks(stride) {
                    for pixel in row[x * factor * 4..(x + 1) * factor * 4].as_chunks::<4>().0 {
                        for (total, &value) in sum.iter_mut().zip(pixel) {
                            *total += value as u32;
                        }
                    }
                }
                let count = ((bottom - top) * factor) as u32;
                self.data.extend(sum.map(|total| (total / count) as u8));
            }
        }
    }

    pub fn frame(&self) -> Frame {
        Frame {
            width: self.width,
            height: self.data.len() / (self.width * 4),
            data: self.data.clone(),
        }
    }
}

/// A small version of the upper `rows` of a picture that is complete.
pub fn small(picture: &Frame, max_width: usize, rows: usize) -> Frame {
    let mut small = Thumbnail::new(picture.width, max_width);
    let rows = rows.min(picture.height);
    small.update(&picture.data[..rows * picture.width * 4], 0);
    small.frame()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(width: usize, rows: std::ops::Range<usize>) -> Vec<u8> {
        rows.flat_map(|y| (0..width).flat_map(move |x| [(x * 7) as u8, (y * 5) as u8, 9, 255]))
            .collect()
    }

    #[test]
    fn growing_gives_the_same_result_as_starting_over() {
        let mut grown = Thumbnail::new(50, 13);
        let mut source = pixels(50, 0..30);
        grown.update(&source, 0);
        // The end is replaced and more is added, like a join does.
        source.truncate(50 * 4 * 21);
        source.extend(pixels(50, 100..143));
        grown.update(&source, 21);
        let mut fresh = Thumbnail::new(50, 13);
        fresh.update(&source, 0);
        assert_eq!(grown.frame().data, fresh.frame().data);
        assert_eq!((grown.frame().width, grown.frame().height), (12, 16));
    }

    #[test]
    fn averages_and_does_not_enlarge() {
        let mut thumbnail = Thumbnail::new(2, 1);
        thumbnail.update(
            &[
                0, 0, 0, 255, 100, 100, 100, 255, 0, 0, 0, 255, 100, 100, 100, 255,
            ],
            0,
        );
        assert_eq!(thumbnail.frame().data, [50, 50, 50, 255]);
        let small = Thumbnail::new(10, 400);
        assert_eq!((small.factor, small.width), (1, 10));
    }
}

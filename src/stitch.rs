//! Joins overlapping viewport captures into one tall image.
//!
//! Pure Rust, no macOS dependencies: everything works on raw BGRA buffers.
//!
//! Each frame is reduced to a small signature: every row is cut into `BANDS` columns, and each
//! cell stores its mean brightness and horizontal texture. Two frames are compared at every
//! possible vertical offset, looking for the longest run of rows that agree. The join is placed
//! *inside* that run, which is what keeps sticky headers and footers out of the seams: a header
//! covers the top of the new frame and a footer covers the bottom of the old one, so neither can
//! be part of the run. The header survives once (from the first frame) and the footer once (from
//! the last frame).

use std::rc::Rc;

/// Tightly packed 8-bit BGRA pixels, top row first.
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

impl Frame {
    pub fn row(&self, y: usize) -> &[u8] {
        let stride = self.width * 4;
        &self.data[y * stride..(y + 1) * stride]
    }

    /// The part from column `x` and row `y` on. It has to be inside the frame.
    pub fn crop(&self, x: usize, y: usize, width: usize, height: usize) -> Self {
        let rows = (y..y + height).flat_map(|y| &self.row(y)[x * 4..(x + width) * 4]);
        Self {
            width,
            height,
            data: rows.copied().collect(),
        }
    }

    /// Width without the strip on the right that may show a scrollbar.
    pub fn usable_width(&self, scrollbar: usize) -> usize {
        self.width - scrollbar.min(self.width / 8)
    }
}

/// What happened to a frame given to [`Stitcher::push`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// First frame; it is kept whole.
    Started,
    /// New rows were added at the bottom.
    Appended(usize),
    /// The frame shows the same content as the previous one.
    Unchanged,
    /// No reliable match. Nothing was added and the frame was dropped.
    NoMatch,
    /// The height limit was reached; the output is complete.
    Full,
}

/// Things worth telling the user about the result.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Notes {
    /// Something beside the content did not scroll with it, such as a fixed sidebar.
    pub fixed_side: bool,
    /// A join in a blank or perfectly repeating area had to rely on the scroll distance.
    pub estimated: bool,
}

const BANDS: usize = 24;
const ALL_BANDS: u32 = (1 << BANDS) - 1;
/// Cell values are brightness levels (0-255) times this.
const FIX: u32 = 16;
/// Two cells are equal when mean and texture differ by at most this.
const CELL_TOLERANCE: u16 = 3 * FIX as u16;
/// Rows that must agree on real detail before a match counts as evidence. A box or a rule has at
/// most four such rows, a line of text has more.
const MIN_EVIDENCE: usize = 5;
/// Shortest run of rows that can hold a join.
const MIN_RUN: usize = 12;
/// How far a scroll may be off and still count as "as expected".
const HINT_SLACK: usize = 2;

struct Signature {
    mean: Vec<[u16; BANDS]>,
    texture: Vec<[u16; BANDS]>,
    /// Bit per band: the cell differs from the one above it.
    edges: Vec<u32>,
}

impl Signature {
    fn new(frame: &Frame, usable_width: usize) -> Self {
        let mut mean = Vec::with_capacity(frame.height);
        let mut texture = Vec::with_capacity(frame.height);
        let mut edges = Vec::with_capacity(frame.height);
        for y in 0..frame.height {
            let row = frame.row(y);
            let (mut m, mut t) = ([0u16; BANDS], [0u16; BANDS]);
            for b in 0..BANDS {
                let (x0, x1) = band_range(b, usable_width);
                if x0 == x1 {
                    continue;
                }
                let (mut sum, mut diff, mut last) = (0u32, 0u32, None);
                for px in row[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                    let luma = (px[0] as u32 * 29 + px[1] as u32 * 150 + px[2] as u32 * 77) >> 8;
                    sum += luma;
                    diff += luma.abs_diff(last.unwrap_or(luma));
                    last = Some(luma);
                }
                let n = (x1 - x0) as u32;
                m[b] = (sum * FIX / n) as u16;
                t[b] = (diff * FIX / n) as u16;
            }
            edges.push(if y == 0 {
                0
            } else {
                differing(&m, &mean[y - 1], &t, &texture[y - 1])
            });
            mean.push(m);
            texture.push(t);
        }
        Self {
            mean,
            texture,
            edges,
        }
    }

    /// Bands where row `y` differs from row `other_y` of `other`.
    fn diff(&self, y: usize, other: &Self, other_y: usize) -> u32 {
        differing(
            &self.mean[y],
            &other.mean[other_y],
            &self.texture[y],
            &other.texture[other_y],
        )
    }
}

fn band_range(band: usize, usable_width: usize) -> (usize, usize) {
    (
        band * usable_width / BANDS,
        (band + 1) * usable_width / BANDS,
    )
}

fn differing(m1: &[u16; BANDS], m2: &[u16; BANDS], t1: &[u16; BANDS], t2: &[u16; BANDS]) -> u32 {
    let mut bits = 0;
    for b in 0..BANDS {
        let off = m1[b].abs_diff(m2[b]) > CELL_TOLERANCE || t1[b].abs_diff(t2[b]) > CELL_TOLERANCE;
        bits |= (off as u32) << b;
    }
    bits
}

/// A possible alignment: row `y` of the new frame shows row `y + offset` of the old one,
/// for `y` in `lo..hi`.
#[derive(Clone, Copy, Debug)]
struct Candidate {
    offset: usize,
    lo: usize,
    hi: usize,
    /// Rows in the run that agree and contain detail.
    evidence: usize,
    /// Every row in the run agrees in every band.
    clean: bool,
    /// Enough of the overlap agrees to join here. Weaker candidates only count as rivals that
    /// make another offset ambiguous.
    covered: bool,
}

enum Search {
    Found(Candidate),
    /// The offset came from the hint because the content itself could not decide.
    Estimated(Candidate),
    Nothing,
}

/// Rows that did not scroll.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Sticky {
    /// Heights of the bars, up to their last row with detail. Plain rows after that may just as
    /// well be blank content, since blank matches blank anywhere.
    header: usize,
    footer: usize,
    /// Heights including those plain rows.
    same_top: usize,
    same_bottom: usize,
}

/// The two frames being compared, old and new.
struct Pair<'a> {
    old: &'a Frame,
    new: &'a Frame,
    old_sig: &'a Signature,
    new_sig: &'a Signature,
    usable_width: usize,
    height: usize,
}

impl Pair<'_> {
    fn has_detail(&self, y: usize, offset: usize, mask: u32) -> bool {
        (self.new_sig.edges[y] | self.old_sig.edges[y + offset]) & mask != 0
    }

    /// Finds sticky bars: rows that are the same at the same position in both frames.
    fn sticky(&self, mask: u32) -> Sticky {
        let h = self.height;
        let same = |y: &usize| self.new_sig.diff(*y, self.old_sig, *y) & mask == 0;
        let top_run = (0..h).take_while(same).count();
        let bottom_run = (0..h).rev().take_while(same).count();
        let detail = |y: &usize| self.has_detail(*y, 0, mask);
        let header = (0..top_run).rev().find(detail).map_or(0, |y| y + 1);
        let footer = (h - bottom_run..h).find(detail).map_or(0, |y| h - y);
        if header + footer > h * 7 / 10 {
            return Sticky::default();
        }
        Sticky {
            header,
            footer,
            same_top: top_run,
            same_bottom: bottom_run,
        }
    }

    /// Best run of agreeing rows for one offset, or `None` if the overlap mostly disagrees.
    fn evaluate(&self, offset: usize, hint: usize, mask: u32, sticky: Sticky) -> Option<Candidate> {
        let Sticky { header, footer, .. } = sticky;
        let end = self.height.checked_sub(offset + footer)?;
        let overlap = end.checked_sub(header)?;
        if overlap < MIN_RUN {
            return None;
        }
        // Plain rows of a bar do not scroll, so they do not count against a match either.
        let plain = (sticky.same_top - header) + (sticky.same_bottom - footer);
        let too_short =
            |run: usize| run < MIN_RUN || run * 100 < overlap.saturating_sub(plain) * 40;
        let soft_limit = mask.count_ones() / 12;
        // Maximum-scoring run of rows (Kadane). Detail counts more than blank rows, and a
        // clearly different row costs more than a few good ones can earn back.
        let (mut score, mut start, mut best) = (0i32, header, (0i32, header, header));
        for y in header..end {
            let bad = (self.new_sig.diff(y, self.old_sig, y + offset) & mask).count_ones();
            score += match bad {
                0 if self.has_detail(y, offset, mask) => 4,
                0 => 1,
                n if n <= soft_limit => -1,
                _ => -8,
            };
            if score <= 0 {
                score = 0;
                start = y + 1;
                // Most offsets are wrong. Stop once no remaining run can be long enough.
                if too_short((best.2 - best.1).max(end - start)) {
                    return None;
                }
            } else if score > best.0 {
                best = (score, start, y + 1);
            }
        }
        let (_, lo, hi) = best;
        let run = hi - lo;
        // The further from the expected distance, the more of the overlap has to agree. The rest
        // may be covered by a header or footer that is only present in one of the frames.
        let off = offset.abs_diff(hint);
        let needed = match off {
            _ if off <= 2 * HINT_SLACK => 40,
            _ if off <= hint / 4 => 60,
            _ => 90,
        };
        let plain_top = lo.min(sticky.same_top).saturating_sub(header);
        let plain_bottom = (self.height - footer)
            .saturating_sub((hi + offset).max(self.height - sticky.same_bottom));
        let overlap = overlap - plain_top - plain_bottom;
        if run < MIN_RUN || run * 100 < overlap * 40 {
            return None;
        }
        let (mut evidence, mut soft, mut hard) = (0, 0, 0);
        for y in lo..hi {
            match (self.new_sig.diff(y, self.old_sig, y + offset) & mask).count_ones() {
                0 => evidence += self.has_detail(y, offset, mask) as usize,
                n if n <= soft_limit => soft += 1,
                _ => hard += 1,
            }
        }
        (hard * 20 <= run && soft * 4 <= run).then_some(Candidate {
            offset,
            lo,
            hi,
            evidence,
            clean: hard + soft == 0,
            covered: run * 100 >= overlap * needed,
        })
    }

    /// Mean per-channel difference on up to `max_rows` rows of the run, and the share of pixels
    /// that are clearly different.
    fn pixel_cost(
        &self,
        c: &Candidate,
        mask: u32,
        detail_only: bool,
        max_rows: usize,
    ) -> (f64, f64) {
        let rows: Vec<usize> = (c.lo..c.hi)
            .filter(|&y| !detail_only || self.has_detail(y, c.offset, mask))
            .collect();
        let (mut sum, mut different, mut count) = (0u64, 0u64, 0u64);
        for &y in rows.iter().step_by(rows.len().div_ceil(max_rows).max(1)) {
            let (new, old) = (self.new.row(y), self.old.row(y + c.offset));
            for b in (0..BANDS).filter(|b| mask >> b & 1 == 1) {
                let (x0, x1) = band_range(b, self.usable_width);
                let pixels = new[x0 * 4..x1 * 4]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(old[x0 * 4..x1 * 4].as_chunks::<4>().0);
                for (p, q) in pixels {
                    let d = [0, 1, 2].map(|i| p[i].abs_diff(q[i]));
                    sum += d.iter().map(|&v| v as u64).sum::<u64>();
                    different += d.iter().any(|&v| v > 32) as u64;
                    count += 1;
                }
            }
        }
        let count = count.max(1) as f64;
        (sum as f64 / (3.0 * count), different as f64 / count)
    }

    /// Finds the offset in `range`, considering only the bands in `mask`.
    fn search(
        &self,
        range: std::ops::Range<usize>,
        hint: usize,
        mask: u32,
        sticky: Sticky,
    ) -> Search {
        let mut candidates: Vec<Candidate> = range
            .filter_map(|d| self.evaluate(d, hint, mask, sticky))
            .collect();
        let near_hint = |c: &Candidate| c.offset.abs_diff(hint) <= HINT_SLACK;
        let strongest = candidates.iter().map(|c| c.evidence).max().unwrap_or(0);

        if strongest < MIN_EVIDENCE {
            candidates.retain(|c| c.clean && near_hint(c));
            // A box edge or a rule is too little to find an offset with, but enough to confirm
            // the expected one to the pixel.
            let confirmed = candidates
                .iter()
                .filter(|c| c.evidence >= 2)
                .map(|c| (self.pixel_cost(c, mask, true, 128), c))
                .filter(|((_, different), _)| *different <= 0.01)
                .min_by(|a, b| a.0.0.total_cmp(&b.0.0));
            if let Some((_, c)) = confirmed {
                return Search::Found(*c);
            }
            // Blank overlap: any offset fits, so only the hint can decide.
            return candidates
                .into_iter()
                .min_by_key(|c| c.offset.abs_diff(hint))
                .map_or(Search::Nothing, Search::Estimated);
        }

        // Large offsets always leave a sliver of blank overlap that "matches". Ignore anything
        // with far less detail than the strongest candidate, unless it is where we expect it.
        candidates.retain(|c| {
            c.evidence * 2 >= strongest || (near_hint(c) && c.evidence >= MIN_EVIDENCE)
        });
        candidates.sort_by_key(|c| std::cmp::Reverse(c.evidence));
        candidates.truncate(200);
        let mut scored: Vec<(f64, Candidate)> = candidates
            .into_iter()
            .map(|c| (self.pixel_cost(&c, mask, true, 128).0, c))
            .collect();
        scored.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (best_cost, best) = scored[0];
        scored.retain(|(cost, _)| *cost <= best_cost * 1.3 + 0.5);

        let unique = scored.len() == 1 || (best_cost < 0.02 && scored[1].0 > 0.1);
        let (choice, estimated) = if unique {
            (best, false)
        } else {
            // Repeating content: several offsets look the same. `scored` is ordered by cost, and
            // `min_by_key` keeps the first of equals.
            match scored
                .iter()
                .map(|(_, c)| *c)
                .filter(near_hint)
                .min_by_key(|c| c.offset.abs_diff(hint))
            {
                Some(c) => (c, true),
                None => return Search::Nothing,
            }
        };
        if !choice.covered || self.pixel_cost(&choice, mask, false, 256).1 > 0.03 {
            return Search::Nothing;
        }
        if estimated {
            Search::Estimated(choice)
        } else {
            Search::Found(choice)
        }
    }

    /// Bands that stay put while the rest moves, widened by one because their edge can fall
    /// inside a neighbouring band.
    fn fixed_bands(&self, Sticky { header, footer, .. }: Sticky) -> u32 {
        let rows = header..self.height - footer;
        let limit = rows.len() / 50;
        let mut fixed = 0u32;
        for b in 0..BANDS {
            let bit = 1 << b;
            let (mut bad, mut detail) = (0, 0);
            for y in rows.clone() {
                bad += (self.new_sig.diff(y, self.old_sig, y) & bit != 0) as usize;
                detail += self.has_detail(y, 0, bit) as usize;
            }
            if bad <= limit && detail >= MIN_EVIDENCE {
                fixed |= bit;
            }
        }
        (fixed | fixed << 1 | fixed >> 1) & ALL_BANDS
    }

    /// Bands that agree at an offset close to the hint.
    fn agreeing_bands(&self, offset: usize, Sticky { header, footer, .. }: Sticky) -> u32 {
        let rows = header..self.height.saturating_sub(offset + footer);
        let mut bad = [0usize; BANDS];
        for y in rows.clone() {
            let bits = self.new_sig.diff(y, self.old_sig, y + offset);
            for (b, n) in bad.iter_mut().enumerate() {
                *n += (bits >> b & 1) as usize;
            }
        }
        (0..BANDS)
            .filter(|&b| bad[b] * 20 <= rows.len())
            .fold(0, |mask, b| mask | 1 << b)
    }

    /// Returns the alignment and whether some columns had to be ignored to find it.
    fn align(&self, hint: usize) -> (Search, bool) {
        let whole = 1..self.height;
        let sticky = self.sticky(ALL_BANDS);
        let mut estimate = Search::Nothing;
        for s in [sticky, Sticky::default()] {
            match self.search(whole.clone(), hint, ALL_BANDS, s) {
                found @ Search::Found(_) => return (found, false),
                e @ Search::Estimated(_) if matches!(estimate, Search::Nothing) => estimate = e,
                _ => {}
            }
            if sticky == Sticky::default() {
                break;
            }
        }
        if !matches!(estimate, Search::Nothing) {
            return (estimate, false);
        }
        // A sidebar that does not scroll at all.
        let fixed = self.fixed_bands(sticky);
        let moving = ALL_BANDS & !fixed;
        if fixed != 0 && moving.count_ones() as usize * 5 >= BANDS * 2 {
            let sticky = self.sticky(moving);
            let result = self.search(whole.clone(), hint, moving, sticky);
            if matches!(result, Search::Found(_)) {
                return (result, true);
            }
        }
        // Something beside the content changed in another way (a sidebar that just became
        // sticky, an animation). Only trust this right where we expect the content to be.
        let near = hint.saturating_sub(2 * HINT_SLACK).max(1)..hint + 2 * HINT_SLACK + 1;
        let mask = near
            .clone()
            .map(|d| self.agreeing_bands(d, sticky))
            .max_by_key(|m| m.count_ones())
            .unwrap_or(0);
        if mask.count_ones() as usize * 2 >= BANDS {
            // Search everywhere, so that repeating content still shows up as ambiguous.
            let result = self.search(whole, hint, mask, sticky);
            if matches!(&result, Search::Found(c) if near.contains(&c.offset)) {
                return (result, true);
            }
        }
        (Search::Nothing, false)
    }

    /// Row of the new frame where it takes over: a plain row near the middle of the run if there
    /// is one, so that a join never runs through text.
    fn seam(&self, c: &Candidate) -> Option<usize> {
        let quarter = (c.hi - c.lo) / 4;
        let middle = (c.lo + c.hi) / 2;
        (c.lo + quarter..c.hi - quarter)
            .filter(|&y| {
                (self.new_sig.diff(y, self.old_sig, y + c.offset)).count_ones() * 2 <= BANDS as u32
            })
            .min_by_key(|&y| {
                let differs = self.new_sig.diff(y, self.old_sig, y + c.offset) != 0;
                let detail = self.has_detail(y, c.offset, ALL_BANDS);
                (differs, detail, y.abs_diff(middle))
            })
    }

    fn identical(&self) -> bool {
        (0..self.height).all(|y| self.new_sig.diff(y, self.old_sig, y) == 0)
    }

    /// Same content apart from something small such as a blinking cursor or a video. The middle
    /// of the frame has to show unchanged detail, so a sticky header alone is not enough.
    fn mostly_identical(&self) -> bool {
        let middle = self.height / 4..self.height * 3 / 4;
        let (mut bad, mut same) = (0, 0);
        for y in 0..self.height {
            let diff = self.new_sig.diff(y, self.old_sig, y);
            bad += diff.count_ones();
            if middle.contains(&y) {
                same += (self.new_sig.edges[y] & !diff).count_ones();
            }
        }
        same >= 3 * bad
    }
}

/// Builds the tall image one frame at a time. Only the previous frame is kept besides the output.
pub struct Stitcher {
    scrollbar: usize,
    max_height: usize,
    out: Vec<u8>,
    prev: Option<(Rc<Frame>, Signature)>,
    covered: usize,
    changed_from: usize,
    /// The last content-based match was where the hint said it would be.
    hint_trusted: bool,
    notes: Notes,
}

impl Stitcher {
    /// `scrollbar` is the width in pixels of the strip on the right that is not compared.
    pub fn new(scrollbar: usize, max_height: usize) -> Self {
        Self {
            scrollbar,
            max_height,
            out: Vec::new(),
            prev: None,
            covered: 0,
            changed_from: 0,
            hint_trusted: false,
            notes: Notes::default(),
        }
    }

    pub fn notes(&self) -> Notes {
        self.notes
    }

    /// Height of the output so far.
    pub fn height(&self) -> usize {
        match &self.prev {
            Some((prev, _)) => self.out.len() / (prev.width * 4),
            None => 0,
        }
    }

    /// The output so far.
    pub fn pixels(&self) -> &[u8] {
        &self.out
    }

    /// First row that the last accepted frame changed.
    pub fn changed_from(&self) -> usize {
        self.changed_from
    }

    /// Whether the middle of the last accepted frame shows nothing at all.
    pub fn is_blank(&self) -> bool {
        self.prev.as_ref().is_some_and(|(_, signature)| {
            let rows = signature.edges.len();
            let middle = &signature.edges[rows / 4..rows * 3 / 4];
            middle.iter().all(|&edges| edges == 0)
        })
    }

    /// Part of the viewport not covered by sticky elements, as far as known.
    pub fn free_height(&self) -> usize {
        self.prev
            .as_ref()
            .map_or(0, |(prev, _)| prev.height - self.covered)
    }

    /// Adds a frame that was captured after scrolling down by about `expected` pixels since the
    /// last frame that was accepted.
    pub fn push(&mut self, frame: impl Into<Rc<Frame>>, expected: usize) -> Step {
        let frame = frame.into();
        let usable_width = frame.usable_width(self.scrollbar);
        let sig = Signature::new(&frame, usable_width);
        let Some((prev, prev_sig)) = &self.prev else {
            self.out = frame.data.clone();
            self.prev = Some((frame, sig));
            return self.limit(Step::Started);
        };
        if (prev.width, prev.height) != (frame.width, frame.height) {
            return Step::NoMatch;
        }
        let pair = Pair {
            old: prev,
            new: &frame,
            old_sig: prev_sig,
            new_sig: &sig,
            usable_width,
            height: frame.height,
        };
        if pair.identical() {
            return Step::Unchanged;
        }
        let (found, ignored_columns) = pair.align(expected);
        let (c, estimated) = match found {
            Search::Found(c) => (c, false),
            _ if pair.mostly_identical() => return Step::Unchanged,
            Search::Estimated(c) if self.hint_trusted => (c, true),
            _ => return Step::NoMatch,
        };
        let Some(seam) = pair.seam(&c) else {
            return Step::NoMatch;
        };

        // The output ends with the bottom of the previous frame. Cut it back to the seam, which
        // also removes a sticky footer, and continue with the new frame.
        let stride = frame.width * 4;
        let keep = self.out.len() - (frame.height - (seam + c.offset)) * stride;
        let added = &frame.data[seam * stride..];
        let missing = (keep + added.len()).saturating_sub(self.out.capacity());
        if missing > 0 {
            // Grow in moderate steps instead of doubling a buffer of several hundred megabytes.
            let extra = keep + added.len() - self.out.len() + self.out.len() / 4;
            if self.out.try_reserve_exact(extra).is_err() {
                return Step::Full;
            }
        }
        self.out.truncate(keep);
        self.changed_from = keep / stride;
        self.out.extend_from_slice(added);

        let Sticky { header, footer, .. } = pair.sticky(ALL_BANDS);
        let bottom = frame.height - (c.hi + c.offset);
        self.covered = (header.max(c.lo) + footer.max(bottom)).min(frame.height / 2);
        if !estimated {
            self.hint_trusted = c.offset.abs_diff(expected) <= HINT_SLACK;
        }
        self.notes.estimated |= estimated;
        self.notes.fixed_side |= ignored_columns;
        self.prev = Some((frame, sig));
        self.limit(Step::Appended(c.offset))
    }

    fn limit(&mut self, step: Step) -> Step {
        let height = self.height();
        if height < self.max_height {
            return step;
        }
        self.out.truncate(self.out.len() / height * self.max_height);
        Step::Full
    }

    /// The finished image, or `None` if no frame was added.
    pub fn finish(mut self) -> Option<Frame> {
        let height = self.height();
        self.out.shrink_to_fit();
        let (prev, _) = self.prev?;
        Some(Frame {
            width: prev.width,
            height,
            data: self.out,
        })
    }
}

/// Whether two captures look the same, ignoring tiny differences. Used to wait for scrolling and
/// loading to settle, so it samples rows instead of checking them all. The rightmost `scrollbar`
/// pixels are ignored, because scrollbars fade in and out.
pub fn looks_same(a: &Frame, b: &Frame, scrollbar: usize) -> bool {
    if (a.width, a.height) != (b.width, b.height) {
        return false;
    }
    let width = a.usable_width(scrollbar);
    let limit = width * a.height.div_ceil(3) / 5000;
    let mut different = 0;
    for y in (0..a.height).step_by(3) {
        let (ra, rb) = (&a.row(y)[..width * 4], &b.row(y)[..width * 4]);
        if ra != rb {
            different += ra
                .as_chunks::<4>()
                .0
                .iter()
                .zip(rb.as_chunks::<4>().0)
                .filter(|(p, q)| (0..3).any(|i| p[i].abs_diff(q[i]) > 10))
                .count();
            if different > limit {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests;

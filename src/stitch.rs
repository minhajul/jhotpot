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

use std::ops::Range;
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
        let mut data = Vec::with_capacity(width * height * 4);
        for y in y..y + height {
            data.extend_from_slice(&self.row(y)[x * 4..(x + width) * 4]);
        }
        Self {
            width,
            height,
            data,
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
    /// The view is this many rows higher up than in the previous frame, for example because the end
    /// of a page bounced. The output now ends with this frame.
    Back(usize),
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
    /// Something was moving by itself where two frames were joined, so it may not fit exactly.
    pub moving: bool,
    /// Frames were joined by the scroll distance alone, because their content did not match.
    pub unmatched: bool,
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
/// Pieces that have to agree on a distance before it counts.
const MIN_VOTES: u32 = 40;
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

/// The distance most pieces of the picture agree on.
#[derive(Clone, Copy, Debug)]
struct Vote {
    offset: usize,
    /// Their share of all pieces that could have.
    share: f64,
    /// The same share for the next best distance.
    rival: f64,
    /// The best distance close to the expected one, with its share.
    expected: Option<(usize, f64)>,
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
    /// As if the frames had come in the other order.
    fn swapped(&self) -> Self {
        Pair {
            old: self.new,
            new: self.old,
            old_sig: self.new_sig,
            new_sig: self.old_sig,
            ..*self
        }
    }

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
    fn search(&self, range: Range<usize>, hint: usize, mask: u32, sticky: Sticky) -> Search {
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

    /// For each row, the pieces with detail that are the same at the same place in both frames, such
    /// as a menu, or a background that does not scroll.
    fn fixed_pieces(&self) -> Vec<u32> {
        (0..self.height)
            .map(|y| {
                let detail = self.new_sig.edges[y] & self.old_sig.edges[y];
                detail & !self.new_sig.diff(y, self.old_sig, y)
            })
            .collect()
    }

    /// Counts how many small pieces of the picture moved by each distance. Unlike `search`, this
    /// does not need whole rows to agree, so it works on pages where a lot stays in place or
    /// changes by itself. The right distance stands out, because pieces only agree by chance at the
    /// others.
    fn vote(&self, hint: usize) -> Option<Vote> {
        let h = self.height;
        let fixed = self.fixed_pieces();
        let count = |offset: usize| {
            let (mut agree, mut all) = (0, 0);
            for y in 0..h - offset {
                let free = !(fixed[y] | fixed[y + offset]);
                let (new, old) = (self.new_sig.edges[y], self.old_sig.edges[y + offset]);
                all += ((new | old) & free).count_ones();
                let both = new & old & free;
                if both != 0 {
                    let diff = self.new_sig.diff(y, self.old_sig, y + offset);
                    agree += (both & !diff).count_ones();
                }
            }
            (agree, all)
        };
        let share = |(agree, all): (u32, u32)| agree as f64 / all.max(1) as f64;
        let enough = |votes: &(u32, u32)| votes.0 >= MIN_VOTES;
        let votes: Vec<(u32, u32)> = (0..h - MIN_RUN)
            .map(|d| if d == 0 { (0, 0) } else { count(d) })
            .collect();
        let most = |distances: Range<usize>, except: Option<usize>| {
            distances
                .filter(|&d| enough(&votes[d]) && except.is_none_or(|e| d.abs_diff(e) > 3))
                .map(|d| (d, share(votes[d])))
                .max_by(|a, b| a.1.total_cmp(&b.1))
        };
        let all = 1..votes.len();
        let (offset, best) = most(all.clone(), None)?;
        let near = hint.saturating_sub(HINT_SLACK).max(1)..(hint + HINT_SLACK + 1).min(all.end);
        Some(Vote {
            offset,
            share: best,
            rival: most(all, Some(offset)).map_or(0.0, |rival| rival.1),
            expected: most(near, None),
        })
    }

    fn align(&self, hint: usize) -> Search {
        let vote = self.vote(hint);
        if let Some(v) = vote {
            let off = v.offset.abs_diff(hint);
            // The further from the expected distance, the clearer it has to be.
            let (share, lead) = match off {
                _ if off <= HINT_SLACK => (0.2, 2.0),
                _ if off <= hint / 4 => (0.15, 2.0),
                _ => (0.3, 3.0),
            };
            if v.share >= share && v.share >= lead * v.rival {
                return Search::Found(self.place(v.offset, hint));
            }
            // Two distances can both be right, when a menu moves less than the content. Different
            // pieces speak for each then, so together they are at most all there are. In repeating
            // content, the same pieces speak for both.
            if let Some((offset, share)) = v.expected {
                let other = if offset.abs_diff(v.offset) <= 3 {
                    v.rival
                } else {
                    v.share
                };
                if share >= 0.25 && share + other <= 0.8 && share >= 0.7 * other {
                    return Search::Found(self.place(offset, hint));
                }
            }
        }
        match self.search_rows(hint) {
            Search::Nothing => {}
            found => return found,
        }
        match vote {
            // Repeating content that also changes: no distance stands out, but the expected one is
            // as good as any.
            Some(Vote {
                expected: Some((offset, share)),
                ..
            }) if share >= 0.15 => Search::Estimated(self.place(offset, hint)),
            _ => Search::Nothing,
        }
    }

    /// The part of the overlap in which to join, for a known distance.
    fn place(&self, offset: usize, hint: usize) -> Candidate {
        let sticky = self.sticky(ALL_BANDS);
        if let Some(c) = self
            .evaluate(offset, hint, ALL_BANDS, sticky)
            .filter(|c| c.covered)
        {
            return c;
        }
        // Rows do not agree well enough to tell where the content is. Leave out bars at the top of
        // the new frame and at the bottom of the old one, and some room for their plain edges.
        let (h, end) = (self.height, self.height - offset);
        let fixed = self.fixed_pieces();
        let bar = |y: &usize| fixed[*y].count_ones() >= 3;
        let room = h / 30;
        let top = (0..h / 3).rev().find(bar).map_or(0, |y| y + room);
        let bottom = (h * 2 / 3..h).find(bar).unwrap_or(h);
        let bottom = bottom.saturating_sub(if bottom < h { room } else { 0 });
        let (lo, hi) = (top.min(end), bottom.saturating_sub(offset).min(end));
        let (lo, hi) = if hi >= lo + MIN_RUN {
            (lo, hi)
        } else {
            (0, end)
        };
        Candidate {
            offset,
            lo,
            hi,
            evidence: 0,
            clean: false,
            covered: true,
        }
    }

    /// Finds the alignment by looking for whole rows that agree. For content that has too little
    /// detail to vote on.
    fn search_rows(&self, hint: usize) -> Search {
        let whole = 1..self.height;
        let sticky = self.sticky(ALL_BANDS);
        let mut estimate = Search::Nothing;
        for s in [sticky, Sticky::default()] {
            match self.search(whole.clone(), hint, ALL_BANDS, s) {
                found @ Search::Found(_) => return found,
                e @ Search::Estimated(_) if matches!(estimate, Search::Nothing) => estimate = e,
                _ => {}
            }
            if sticky == Sticky::default() {
                break;
            }
        }
        if !matches!(estimate, Search::Nothing) {
            return estimate;
        }
        // A sidebar that does not scroll at all.
        let fixed = self.fixed_bands(sticky);
        let moving = ALL_BANDS & !fixed;
        if fixed != 0 && moving.count_ones() as usize * 5 >= BANDS * 2 {
            let sticky = self.sticky(moving);
            let result = self.search(whole.clone(), hint, moving, sticky);
            if matches!(result, Search::Found(_)) {
                return result;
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
                return result;
            }
        }
        Search::Nothing
    }

    /// Row of the new frame where it takes over, and what is wrong with it. Prefers plain rows near
    /// the middle, where nothing is fixed or moves by itself, so that joins do not run through text.
    fn seam(&self, c: &Candidate) -> Option<(usize, Notes)> {
        const NEAR: usize = 4;
        let fixed = self.fixed_pieces();
        let (h, offset) = (self.height, c.offset);
        let rows =
            |y: usize, around: usize| y.saturating_sub(around)..(y + around + 1).min(h - offset);
        let wrong = |y: usize| self.new_sig.diff(y, self.old_sig, y + offset);
        // Some pieces of a text look the same by chance, but those fit the movement as well.
        let stuck = |y: usize| (fixed[y] | fixed[y + offset]) & wrong(y);
        let cost: Vec<u32> = (0..h - offset)
            .map(|y| {
                let detail = self.new_sig.edges[y] | self.old_sig.edges[y + offset];
                4 * wrong(y).count_ones() + detail.count_ones()
            })
            .collect();
        let quarter = if c.clean { (c.hi - c.lo) / 4 } else { 0 };
        let middle = (c.lo + c.hi) / 2;
        let seam = (c.lo + quarter..c.hi - quarter).min_by_key(|&y| {
            let around: u32 = rows(y, NEAR).map(|y| cost[y]).sum();
            (
                16 * cost[y] + around + y.abs_diff(middle) as u32 / 8,
                y.abs_diff(middle),
            )
        })?;
        // A menu has gaps between its lines, so look a bit further.
        let mut stuck_rows = [0; BANDS];
        for y in rows(seam, 5 * NEAR) {
            for (b, count) in stuck_rows.iter_mut().enumerate() {
                *count += stuck(y) >> b & 1;
            }
        }
        let is_stuck = stuck_rows.iter().any(|&count| count >= 3);
        let notes = Notes {
            fixed_side: is_stuck,
            moving: rows(seam, NEAR).any(|y| wrong(y) & !stuck(y) != 0) && !is_stuck,
            ..Notes::default()
        };
        Some((seam, notes))
    }

    fn identical(&self) -> bool {
        (0..self.height).all(|y| self.new_sig.diff(y, self.old_sig, y) == 0)
    }

    /// Whether most of what can be seen is where it was, so that the scrolling probably did nothing
    /// and only an animation makes a difference.
    fn stands_still(&self, expected: usize) -> bool {
        // Unless something big stays in the middle, with the page moving behind it. Then the expected
        // distance stands out a little.
        let vote = self.vote(expected);
        if let Some(Vote {
            offset,
            rival,
            expected: Some((close, share)),
            ..
        }) = vote
            && offset.abs_diff(close) <= 3
            && share >= 0.05
            && share >= 1.5 * rival
        {
            return false;
        }
        let count = |pieces: u32| pieces.count_ones();
        let still: u32 = self.fixed_pieces().into_iter().map(count).sum();
        let edges = self.old_sig.edges.iter().zip(&self.new_sig.edges);
        let all: u32 = edges.map(|(old, new)| count(old | new)).sum();
        still * 2 > all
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
    /// Set after `push_unmatched` until the next real match: the height up to which the output was
    /// kept, and the rows that were there after it.
    unproven: Option<(usize, Vec<u8>)>,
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
            unproven: None,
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
        self.add(frame.into(), expected, false)
    }

    /// Adds a frame for which `push` found no match, at the expected distance. That is only right if
    /// the page itself moved as expected, and just what is on it changed. So this refuses unless the
    /// distance was right before, and what it adds is dropped by `finish` unless a frame after it
    /// matches again.
    pub fn push_unmatched(&mut self, frame: impl Into<Rc<Frame>>, expected: usize) -> Step {
        let frame = frame.into();
        if !self.hint_trusted || expected == 0 || expected + MIN_RUN >= frame.height {
            return Step::NoMatch;
        }
        self.add(frame, expected, true)
    }

    fn add(&mut self, frame: Rc<Frame>, expected: usize, unmatched: bool) -> Step {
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
        let (c, estimated) = match pair.align(expected) {
            Search::Found(c) => (c, false),
            _ if unmatched && pair.stands_still(expected) => return Step::Unchanged,
            _ if unmatched => (pair.place(expected, expected), true),
            _ if pair.mostly_identical() => return Step::Unchanged,
            Search::Estimated(c) if self.hint_trusted => (c, true),
            _ => {
                let back = pair.swapped().vote(1);
                let Some(v) = back.filter(|v| v.share >= 0.4 && v.share >= 3.0 * v.rival) else {
                    return Step::NoMatch;
                };
                // The output ends with the previous frame, whose last rows are out of view now.
                let rows = v
                    .offset
                    .min(self.out.len() / (frame.width * 4) - frame.height);
                self.notes.unmatched |= self.unproven.take().is_some();
                self.out.truncate(self.out.len() - rows * frame.width * 4);
                self.changed_from = self.out.len() / (frame.width * 4) - frame.height;
                self.prev = Some((frame, sig));
                return Step::Back(rows);
            }
        };
        let Some((seam, notes)) = pair.seam(&c) else {
            return Step::NoMatch;
        };
        // Everything can look wrong at an unmatched join. It has a note of its own.
        let notes = if unmatched { Notes::default() } else { notes };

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
        if !estimated && self.unproven.take().is_some() {
            self.notes.unmatched = true;
        } else if unmatched && self.unproven.is_none() {
            self.unproven = Some((keep, self.out[keep..].to_vec()));
        }
        self.out.truncate(keep);
        self.changed_from = keep / stride;
        self.out.extend_from_slice(added);

        let Sticky { header, footer, .. } = pair.sticky(ALL_BANDS);
        let bottom = frame.height - (c.hi + c.offset);
        self.covered = (header.max(c.lo) + footer.max(bottom)).min(frame.height / 2);
        if !estimated {
            // A few pixels do not matter where nothing can be seen, which is when it is used.
            self.hint_trusted = c.offset.abs_diff(expected) <= HINT_SLACK.max(expected / 64);
        }
        self.notes.estimated |= estimated && !unmatched;
        self.notes.fixed_side |= notes.fixed_side;
        self.notes.moving |= notes.moving;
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

    /// Whether `push_unmatched` added something that no real match has confirmed yet.
    pub fn is_unproven(&self) -> bool {
        self.unproven.is_some()
    }

    /// Drops what `push_unmatched` added since the last real match. Returns whether there was any.
    pub fn drop_unproven(&mut self) -> bool {
        let Some((keep, tail)) = self.unproven.take() else {
            return false;
        };
        self.out.truncate(keep);
        self.out.extend(tail);
        self.changed_from = 0;
        true
    }

    /// The finished image, or `None` if no frame was added.
    pub fn finish(mut self) -> Option<Frame> {
        self.drop_unproven();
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

/// Whether two pixels are clearly different.
fn differ(p: &[u8], q: &[u8]) -> bool {
    (0..3).any(|i| p[i].abs_diff(q[i]) > 10)
}

/// What changed between two pictures of a view.
pub struct Change {
    /// From the first to the last column that changed in more than a few rows, which a counter or a
    /// small animation does not do.
    pub columns: Range<usize>,
    /// Only a box in the middle of something that stands still, such as a video, or a list inside
    /// the page.
    pub boxed: bool,
}

/// `None` if there is no change worth mentioning.
pub fn change(a: &Frame, b: &Frame) -> Option<Change> {
    const EACH: usize = 4;
    let height = a.height;
    if (a.width, height) != (b.width, b.height) {
        return None;
    }
    let mut counts = vec![0; a.width];
    let changed: Vec<usize> = (0..height)
        .step_by(EACH)
        .filter(|&y| a.row(y) != b.row(y))
        .collect();
    for &y in &changed {
        let pixels = a.row(y).as_chunks::<4>().0.iter();
        let pixels = pixels.zip(b.row(y).as_chunks::<4>().0);
        for (count, (p, q)) in counts.iter_mut().zip(pixels) {
            *count += differ(p, q) as usize;
        }
    }
    let many = |&count: &usize| count * 50 * EACH > height;
    let columns = counts.iter().position(many)?..counts.iter().rposition(many)? + 1;
    let part = |f: &Frame, y: usize| f.row(y)[columns.start * 4..columns.end * 4].to_vec();
    let clearly = |p: &[u8], q: &[u8]| {
        let mut pixels = p.as_chunks::<4>().0.iter().zip(q.as_chunks::<4>().0);
        pixels.any(|(p, q)| differ(p, q))
    };
    let moved = |y: &&usize| clearly(&part(a, **y), &part(b, **y));
    let top = *changed.iter().find(moved)?;
    let bottom = *changed.iter().rfind(moved)?;
    // Bars at the upper and lower edge of a page stand still as well.
    let still = (height * 3 / 20..height * 17 / 20)
        .step_by(EACH)
        .filter(|y| !(top..=bottom).contains(y))
        .filter(|&y| clearly(&part(a, y), &part(a, y - EACH)));
    let boxed = (bottom - top) * 20 < height * 11 && still.count() >= 4;
    Some(Change { columns, boxed })
}

/// The columns that scroll, given two pictures of a view before and after some scrolling. `None` if
/// that is all of them, or if it is not clear. Many apps have lists beside the part that scrolls.
pub fn scrolling_columns(a: &Frame, b: &Frame, scrollbar: usize) -> Option<Range<usize>> {
    let (width, height) = (a.width, a.height);
    let changed = change(a, b)?.columns;
    let pixel = |f: &Frame, x: usize, y: usize| -> [u8; 3] {
        let i = (y * width + x) * 4;
        [f.data[i], f.data[i + 1], f.data[i + 2]]
    };
    let moved = |x: usize, y: usize| differ(&pixel(a, x, y), &pixel(b, x, y));
    // The bars above and below the part that scrolls can go across everything.
    let in_view = |y: &usize| changed.clone().step_by(3).any(|x| moved(x, *y));
    let (top, bottom) = ((0..height).find(in_view)?, (0..height).rfind(in_view)?);
    let rows: Vec<usize> = (top..bottom).step_by(2).collect();
    // The text that moved has a margin. It ends at a line, at another colour, or halfway to what
    // stays in place.
    let edge = |x: usize, next: usize| {
        let changes = |&&y: &&usize| differ(&pixel(a, x, y), &pixel(a, next, y));
        rows.iter().filter(changes).count() * 2 > rows.len()
    };
    let stays = |x: usize| {
        let still = |y: &&[usize]| {
            differ(&pixel(a, x, y[0]), &pixel(a, x, y[1])) && !moved(x, y[0]) && !moved(x, y[1])
        };
        let moves = rows.iter().filter(|&&y| moved(x, y)).count();
        // More than the lines of a bar or two.
        rows.windows(2).filter(still).count() > moves.max(8)
    };
    // The strip at either side can show the edge of the window or a scrollbar.
    let strip = scrollbar.min(width / 8);
    let mut start = changed.start;
    while start > strip && !edge(start - 1, start) {
        if stays(start - 1) {
            start = (start + changed.start) / 2;
            break;
        }
        start -= 1;
    }
    if start <= strip {
        start = 0;
    }
    let mut end = changed.end;
    while end < width - strip && !edge(end, end - 1) {
        if stays(end) {
            end = (end + changed.end) / 2;
            break;
        }
        end += 1;
    }
    if end >= width - strip {
        end = width;
    }
    let left_out = start.max(width - end);
    (left_out * 12 >= width && (end - start) * 4 >= width).then_some(start..end)
}

/// Windows have rounded corners, which are see-through in a picture. Continues the page into the ones
/// at the lower edge with the nearest colour.
pub fn fill_corners(frame: &mut Frame) {
    let (width, height) = (frame.width, frame.height);
    for y in height.saturating_sub(100)..height {
        let row = &mut frame.data[y * width * 4..][..width * 4];
        let pixels = row.as_chunks_mut::<4>().0;
        let solid = |p: &[u8; 4]| p[3] == 255;
        // Only corners: more than that is see-through for another reason.
        let limit = (width / 4).min(100);
        if let Some(first @ 1..) = pixels.iter().position(solid).filter(|&x| x < limit) {
            let color = pixels[first];
            pixels[..first].fill(color);
        }
        if let Some(last) = pixels.iter().rposition(solid)
            && width - last < limit
        {
            let color = pixels[last];
            pixels[last + 1..].fill(color);
        }
    }
}

/// Share of the pixels that are clearly different in two captures, from 0 to 1. Used to wait for
/// scrolling and loading to settle, so it samples rows instead of checking them all. The rightmost
/// `scrollbar` pixels are ignored, because scrollbars fade in and out.
pub fn changed_share(a: &Frame, b: &Frame, scrollbar: usize) -> f64 {
    if (a.width, a.height) != (b.width, b.height) {
        return 1.0;
    }
    let width = a.usable_width(scrollbar);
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
        }
    }
    different as f64 / (width * a.height.div_ceil(3)) as f64
}

#[cfg(test)]
mod tests;

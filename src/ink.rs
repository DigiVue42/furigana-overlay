//! Follows letters drawn over a moving picture, such as subtitles. Only the
//! pixels of the letters and their outline count, never what is behind them.

use std::collections::HashMap;

use image::RgbImage;

use crate::colour::{Rgb, distance};
use crate::ocr::{self, Rect};

/// Colours of subtitle letters: the inside, and what surrounds them closely
/// (an outline, a shadow or a dark box).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paint {
    pub fill: Rgb,
    pub outline: Rgb,
}

impl Paint {
    fn is_fill(&self, c: Rgb) -> bool {
        distance(c, self.fill) < 75.0
    }

    fn is_outline(&self, c: Rgb) -> bool {
        distance(c, self.outline) < 90.0
    }

    pub fn similar(&self, other: &Paint) -> bool {
        distance(self.fill, other.fill) < 60.0 && distance(self.outline, other.outline) < 80.0
    }
}

/// How far from the inside of a letter its outline can start.
const REACH: u32 = 3;

/// Finds the two colours that keep meeting in a picture of a subtitle line.
pub fn paint(crop: &RgbImage) -> Option<Paint> {
    let (w, h) = crop.dimensions();
    if w < 16 || h < 8 {
        return None;
    }
    type Bucket = [u8; 3];
    /// How many, and the sums of both colours.
    type Votes = (u32, [u32; 3], [u32; 3]);
    let bucket = |c: Rgb| -> Bucket { c.map(|v| v >> 5) };
    let mut votes: HashMap<(Bucket, Bucket), Votes> = HashMap::new();
    for y in 0..h {
        for x in 0..w - REACH {
            let (a, b) = (crop.get_pixel(x, y).0, crop.get_pixel(x + REACH, y).0);
            if distance(a, b) < 170.0 {
                continue;
            }
            let (a, b) = if bucket(a) <= bucket(b) { (a, b) } else { (b, a) };
            let vote = votes.entry((bucket(a), bucket(b))).or_default();
            vote.0 += 1;
            for i in 0..3 {
                vote.1[i] += u32::from(a[i]);
                vote.2[i] += u32::from(b[i]);
            }
        }
    }
    let (count, a, b) = votes.into_values().max_by_key(|(count, a, _)| (*count, *a))?;
    if count < w * h / 60 {
        return None;
    }
    let (a, b) = (a.map(|v| (v / count) as u8), b.map(|v| (v / count) as u8));
    // The inside of a letter has the outline on both sides; the outline has
    // the picture on one of them.
    let enclosed = |paint: Paint| {
        let (mut runs, mut closed) = (0u32, 0u32);
        for y in 0..h {
            let row: Vec<Rgb> = (0..w).map(|x| crop.get_pixel(x, y).0).collect();
            let mut x = 0;
            while x < row.len() {
                if !paint.is_fill(row[x]) {
                    x += 1;
                    continue;
                }
                let start = x;
                while x < row.len() && paint.is_fill(row[x]) {
                    x += 1;
                }
                let near = REACH as usize + 1;
                let left = row[start.saturating_sub(near)..start].iter().any(|&c| paint.is_outline(c));
                let right = row[x..(x + near).min(row.len())].iter().any(|&c| paint.is_outline(c));
                runs += 1;
                closed += u32::from(left && right);
            }
        }
        // Letters hardly touch the edge; a plain page or box around them does.
        let edge = (0..w).flat_map(|x| [(x, 0), (x, h - 1)]);
        let outside = edge.filter(|&(x, y)| paint.is_fill(crop.get_pixel(x, y).0)).count();
        closed as f32 / runs.max(1) as f32 - 0.5 * outside as f32 / (2 * w) as f32
    };
    let one = Paint { fill: a, outline: b };
    let other = Paint { fill: b, outline: a };
    Some(if enclosed(one) > enclosed(other) { one } else { other })
}

/// The pixels of an area that belong to letters.
#[derive(Clone)]
pub struct Mask {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    bits: Vec<bool>,
}

impl Mask {
    pub fn new(image: &RgbImage, area: Rect, paint: Paint) -> Mask {
        let (x, y) = (area.x.max(0.0) as u32, area.y.max(0.0) as u32);
        let w = (area.right().ceil() as u32).min(image.width()).saturating_sub(x);
        let h = (area.bottom().ceil() as u32).min(image.height()).saturating_sub(y);
        let (width, data) = (image.width() as usize, image.as_raw());
        let at = |px: u32, py: u32| -> Rgb {
            let i = ((y + py) as usize * width + (x + px) as usize) * 3;
            [data[i], data[i + 1], data[i + 2]]
        };
        let mut bits = vec![false; (w * h) as usize];
        for py in 0..h {
            for px in 0..w {
                if !paint.is_fill(at(px, py)) {
                    continue;
                }
                // Bright scenery has the same colour, but no outline beside it.
                let beside = (1..=REACH + 2).any(|d| {
                    px >= d && paint.is_outline(at(px - d, py)) || px + d < w && paint.is_outline(at(px + d, py))
                });
                let above = || (1..=REACH + 2).any(|d| {
                    py >= d && paint.is_outline(at(px, py - d)) || py + d < h && paint.is_outline(at(px, py + d))
                });
                bits[(py * w + px) as usize] = beside || above();
            }
        }
        Mask { x, y, w, h, bits }
    }

    fn same_place(&self, other: &Mask) -> bool {
        (self.x, self.y, self.w, self.h) == (other.x, other.y, other.w, other.h)
    }

    /// Keeps only pixels that are in both.
    pub fn and(mut self, other: &Mask) -> Mask {
        if self.same_place(other) {
            self.bits.iter_mut().zip(&other.bits).for_each(|(a, b)| *a &= b);
        } else {
            self.bits.fill(false);
        }
        self
    }

    /// Top of the `size` rows that look most like a line of letters: those
    /// where letters begin and end most often. Scenery of the same colour
    /// that touches them does so rarely.
    pub fn line_top(&self, size: f32) -> f32 {
        let rows: Vec<u32> = (0..self.h as usize)
            .map(|y| &self.bits[y * self.w as usize..(y + 1) * self.w as usize])
            .map(|row| row.windows(2).filter(|p| p[0] != p[1]).count() as u32)
            .collect();
        let size = (size.round() as usize).clamp(1, rows.len().max(1));
        let sums: Vec<u32> = rows.windows(size).map(|w| w.iter().sum()).collect();
        let most = sums.iter().max().copied().unwrap_or(0);
        // Of equally good places, the middle one.
        let best: Vec<usize> = (0..sums.len()).filter(|&i| sums[i] == most).collect();
        self.y as f32 + best.get(best.len() / 2).copied().unwrap_or(0) as f32
    }

    /// The pixels without straight lines longer than any stroke of a letter,
    /// such as the frame around a text box.
    fn without_long_runs(&self, longest: usize) -> Vec<bool> {
        let (w, h) = (self.w as usize, self.h as usize);
        let mut kept = self.bits.clone();
        let mut clear = |length: usize, at: &dyn Fn(usize) -> usize| {
            let mut start = 0;
            for i in 0..=length {
                if i < length && self.bits[at(i)] {
                    continue;
                }
                if i - start > longest {
                    (start..i).for_each(|j| kept[at(j)] = false);
                }
                start = i + 1;
            }
        };
        (0..w).for_each(|x| clear(h, &|y| y * w + x));
        (0..h).for_each(|y| clear(w, &|x| y * w + x));
        kept
    }

    /// Adds the pixels of `other`.
    pub fn or(mut self, other: &Mask) -> Mask {
        if self.same_place(other) {
            self.bits.iter_mut().zip(&other.bits).for_each(|(a, b)| *a |= b);
        }
        self
    }

    /// Removes pixels that are in `other`.
    pub fn without(mut self, other: &Mask) -> Mask {
        if self.same_place(other) {
            self.bits.iter_mut().zip(&other.bits).for_each(|(a, b)| *a &= !b);
        }
        self
    }

    pub fn erase(&mut self, rect: &Rect) {
        for py in 0..self.h {
            let y = (self.y + py) as f32;
            if y < rect.y || y > rect.bottom() {
                continue;
            }
            for px in 0..self.w {
                let x = (self.x + px) as f32;
                if x >= rect.x && x <= rect.right() {
                    self.bits[(py * self.w + px) as usize] = false;
                }
            }
        }
    }

    pub fn count(&self) -> usize {
        self.bits.iter().filter(|b| **b).count()
    }

    /// The boxes around lines of letters about `size` pixels high.
    pub fn lines(&self, size: f32) -> Vec<Rect> {
        let strokes = self.without_long_runs((size * 1.6) as usize);
        let row = |y: u32| &strokes[(y * self.w) as usize..((y + 1) * self.w) as usize];
        // A wide gap means that something else is in the same rows.
        let wide = (size * 1.6) as u32;
        let mut found = Vec::new();
        let columns = (0..self.w).filter(|&x| (0..self.h).any(|y| row(y)[x as usize]));
        for (from, to) in spans(columns, wide) {
            let part = |y: u32| &row(y)[from as usize..to as usize];
            let rows = (0..self.h).filter(|&y| part(y).iter().filter(|b| **b).count() > 1);
            for (top, bottom) in spans(rows, (size * 0.12) as u32) {
                if ((bottom - top) as f32) < size * 0.45 {
                    continue;
                }
                // Lines set very close together form one span.
                let parts = ((bottom - top) as f32 / size).round().max(1.0) as u32;
                let height = (bottom - top) / parts;
                for n in 0..parts {
                    let (top, bottom) = (top + height * n, if n + 1 == parts { bottom } else { top + height * (n + 1) });
                    let columns = (from..to).filter(|&x| (top..bottom).any(|y| row(y)[x as usize]));
                    for (left, right) in spans(columns, wide).into_iter().filter(|(l, r)| (r - l) as f32 > size * 0.6) {
                        found.push(Rect {
                            x: (self.x + left) as f32,
                            y: (self.y + top) as f32,
                            w: (right - left) as f32,
                            h: (bottom - top) as f32,
                        });
                    }
                }
            }
        }
        found
    }

    /// The box around the letters of one line, ignoring stray pixels.
    pub fn bounds(&self) -> Option<Rect> {
        let total = self.count();
        if total < 12 {
            return None;
        }
        let limits = |counts: Vec<usize>, least: usize| {
            let first = counts.iter().position(|&c| c >= least)?;
            let last = counts.iter().rposition(|&c| c >= least)?;
            Some((first as f32, (last + 1 - first) as f32))
        };
        let row = |y: u32| (0..self.w).filter(|&x| self.bits[(y * self.w + x) as usize]).count();
        let column = |x: u32| (0..self.h).filter(|&y| self.bits[(y * self.w + x) as usize]).count();
        let (y, h) = limits((0..self.h).map(row).collect(), (total / self.h as usize / 6).max(2))?;
        let (x, w) = limits((0..self.w).map(column).collect(), 2)?;
        Some(Rect { x: self.x as f32 + x, y: self.y as f32 + y, w, h })
    }
}

/// Joins numbers in rising order that are at most `gap` apart into ranges.
fn spans(numbers: impl Iterator<Item = u32>, gap: u32) -> Vec<(u32, u32)> {
    let mut spans: Vec<(u32, u32)> = Vec::new();
    for n in numbers {
        match spans.last_mut() {
            Some(span) if n <= span.1 + gap => span.1 = n + 1,
            _ => spans.push((n, n + 1)),
        }
    }
    spans
}

/// Some pixels of a line of letters, to tell whether it is still there.
#[derive(Clone, Debug)]
pub struct Trace {
    paint: Paint,
    fill: Vec<(u32, u32)>,
    outline: Vec<(u32, u32)>,
}

impl Trace {
    /// `None` if there are too few letters to follow.
    pub fn new(image: &RgbImage, area: Rect, paint: Paint) -> Option<Trace> {
        const SAMPLES: usize = 500;
        let mask = Mask::new(image, area, paint);
        let fill: Vec<(u32, u32)> = (0..mask.h)
            .flat_map(|y| (0..mask.w).map(move |x| (x, y)))
            .filter(|&(x, y)| mask.bits[(y * mask.w + x) as usize])
            .map(|(x, y)| (mask.x + x, mask.y + y))
            .collect();
        if fill.len() < 20 {
            return None;
        }
        let step = fill.len().div_ceil(SAMPLES);
        let fill: Vec<(u32, u32)> = fill.into_iter().step_by(step).collect();
        let outline = fill
            .iter()
            .filter_map(|&(x, y)| {
                (1..=REACH + 2)
                    .flat_map(|d| [(x.wrapping_sub(d), y), (x + d, y), (x, y.wrapping_sub(d)), (x, y + d)])
                    .find(|&(x, y)| {
                        x < image.width() && y < image.height() && paint.is_outline(image.get_pixel(x, y).0)
                    })
            })
            .collect();
        Some(Trace { paint, fill, outline })
    }

    /// How much of the letters is still there, from 0 to 1.
    pub fn share(&self, image: &RgbImage) -> f32 {
        let share = |points: &[(u32, u32)], colour: Rgb| {
            let same = points.iter().filter(|&&(x, y)| {
                x < image.width() && y < image.height() && distance(image.get_pixel(x, y).0, colour) < 110.0
            });
            same.count() as f32 / points.len().max(1) as f32
        };
        // The outline is thinner, so more of it is blurred.
        share(&self.fill, self.paint.fill).min(share(&self.outline, self.paint.outline) + 0.1)
    }
}

/// The colours of the letters inside a box that may be a subtitle.
pub fn paint_in(image: &RgbImage, area: Rect) -> Option<Paint> {
    paint(&ocr::crop(image, area))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_frame_of_a_text_box_does_not_join_lines() {
        let paint = Paint { fill: [250; 3], outline: [10; 3] };
        let image = RgbImage::from_fn(200, 100, |x, y| {
            let text = x > 20 && x < 150 && x % 6 < 3 && ((20..40).contains(&y) || (60..80).contains(&y));
            image::Rgb(if text || (190..193).contains(&x) { paint.fill } else { paint.outline })
        });
        let area = Rect { x: 0.0, y: 0.0, w: 200.0, h: 100.0 };
        let lines = Mask::new(&image, area, paint).lines(20.0);
        assert_eq!(lines.iter().map(|l| (l.y, l.h)).collect::<Vec<_>>(), [(20.0, 20.0), (60.0, 20.0)]);
    }

    #[test]
    fn tells_letters_from_the_box_around_them() {
        for (letters, page) in [([236; 3], [17; 3]), ([20; 3], [250; 3])] {
            // Bold strokes that are close together.
            let crop = RgbImage::from_fn(120, 30, |x, y| {
                let stroke = (4..26).contains(&y) && (4..116).contains(&x) && x % 8 < 5;
                image::Rgb(if stroke { letters } else { page })
            });
            assert_eq!(paint(&crop), Some(Paint { fill: letters, outline: page }));
        }
    }

    const WHITE: Rgb = [250, 250, 250];
    const BLACK: Rgb = [5, 5, 5];

    /// Four outlined blocks for letters over a picture that depends on `time`.
    fn frame(time: u32, letters: bool) -> RgbImage {
        RgbImage::from_fn(300, 100, |x, y| {
            let (cx, cy) = (x as i32 - 100, y as i32 - 50);
            let stroke = |margin: i32| {
                (0..100 + margin).contains(&(cx + margin))
                    && (cx.rem_euclid(14) < 5 + margin || cx.rem_euclid(14) >= 14 - margin)
                    && (-margin..24 + margin).contains(&cy)
            };
            image::Rgb(if letters && stroke(0) {
                WHITE
            } else if letters && stroke(2) {
                BLACK
            } else {
                [(x + time * 40) as u8, (y * 2 + time * 25) as u8, (time * 60) as u8]
            })
        })
    }

    #[test]
    fn follows_letters_over_a_moving_picture() {
        let first = frame(0, true);
        let area = Rect { x: 90.0, y: 40.0, w: 125.0, h: 45.0 };
        let paint = paint_in(&first, area).unwrap();
        assert!(paint.similar(&Paint { fill: WHITE, outline: BLACK }), "{paint:?}");
        let trace = Trace::new(&first, area, paint).unwrap();
        for time in 1..6 {
            assert!(trace.share(&frame(time, true)) > 0.95);
            assert!(trace.share(&frame(time, false)) < 0.5);
        }
        let still = Mask::new(&frame(1, true), whole(), paint).and(&Mask::new(&frame(2, true), whole(), paint));
        let lines = still.lines(24.0);
        assert_eq!(lines.len(), 1);
        assert!((lines[0].x - 100.0).abs() < 3.0 && (lines[0].h - 24.0).abs() < 3.0, "{lines:?}");
    }

    fn whole() -> Rect {
        Rect { x: 0.0, y: 0.0, w: 300.0, h: 100.0 }
    }
}

//! Finds and reads text lines with the PP-OCRv6 "small" models on the CPU.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use image::{RgbImage, imageops};
use rten::{Model, ModelOptions, RunOptions, ThreadPool};
use rten_tensor::NdTensor;
use rten_tensor::prelude::*;

static DETECT: &[u8] = include_bytes!("../assets/detect.onnx");
static RECOGNISE: &[u8] = include_bytes!("../assets/recognise.onnx");

/// Rectangle in pixels of the captured image.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn overlaps(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn union(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Rect { x, y, w: self.right().max(o.right()) - x, h: self.bottom().max(o.bottom()) - y }
    }
}

#[derive(Clone, Debug)]
pub struct Glyph {
    pub ch: char,
    pub rect: Rect,
}

#[derive(Clone, Debug)]
pub struct Line {
    pub rect: Rect,
    pub vertical: bool,
    pub glyphs: Vec<Glyph>,
    /// Furigana that is already printed next to this line.
    pub printed: Vec<Rect>,
    /// How sure the recogniser is on average, from 0 to 1.
    pub confidence: f32,
}

impl Line {
    pub fn text(&self) -> String {
        self.glyphs.iter().map(|g| g.ch).collect()
    }
    /// Moves the line down by `dy` pixels.
    pub fn shift(&mut self, dy: f32) {
        self.rect.y += dy;
        self.glyphs.iter_mut().for_each(|g| g.rect.y += dy);
        self.printed.iter_mut().for_each(|r| r.y += dy);
    }

    /// Size of one character: the line height, or the column width when vertical.
    pub fn size(&self) -> f32 {
        if self.vertical { self.rect.w } else { self.rect.h }
    }
}

pub struct Ocr {
    detect: Model,
    recognise: Model,
    /// Classes worth considering, with the character each one stands for.
    classes: Vec<(usize, char)>,
    /// One single-threaded pool per line that is read at the same time.
    pools: Vec<Arc<ThreadPool>>,
    background: Arc<ThreadPool>,
}

/// Characters with their centres as fractions of the width, and how sure the
/// recogniser is on average.
struct Reading {
    chars: Vec<(char, f32)>,
    confidence: f32,
}

const LINE_HEIGHT: u32 = 48;
/// Shorter windows are enlarged to this height so that small text is still found.
const MIN_SIDE: f32 = 736.0;
/// Larger windows are reduced for detection only; reading uses full resolution.
const MAX_SIDE: f32 = 1600.0;

impl Ocr {
    pub fn new() -> Result<Ocr> {
        let load = |data: &'static [u8]| {
            let mut options = ModelOptions::with_all_ops();
            options.prepack_weights(true);
            options.load_static_slice(data)
        };
        let recognise = load(RECOGNISE)?;
        let list = metadata_value(RECOGNISE, "character").context("the model has no character list")?;
        // Class 0 is "no character" and the class after the list is a space.
        let kanji: HashSet<char> = include_str!("../assets/characters.txt").chars().collect();
        let variants: HashMap<char, char> = include_str!("../assets/variants.txt")
            .lines()
            .filter_map(|pair| {
                let mut chars = pair.chars();
                Some((chars.next()?, chars.next()?))
            })
            .collect();
        let written_in_japanese = |c: &char| match c {
            '\u{20}'..='\u{7E}' | '\u{3000}'..='\u{30FF}' | '\u{FF01}'..='\u{FFE5}' => true,
            '…' | '―' | '—' | '“' | '”' | '○' | '●' | '◎' | '△' | '▽' | '□' | '■' | '★' | '☆' | '♪' | '→'
            | '←' | '↑' | '↓' | '×' | '÷' => true,
            c => kanji.contains(c),
        };
        let mut classes = vec![(0, '\0')];
        let mut last = 0;
        for (i, line) in list.split('\n').enumerate() {
            last = i + 1;
            // A Chinese form, such as 擊, counts as its Japanese one, 撃.
            let c = line.chars().next().map(|c| variants.get(&c).copied().unwrap_or(c));
            if let Some(c) = c.filter(written_in_japanese) {
                classes.push((last, c));
            }
        }
        classes.push((last + 1, ' '));
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 8);
        let pools = (0..cores).map(|_| Arc::new(ThreadPool::with_num_threads(1))).collect();
        let background = Arc::new(ThreadPool::with_num_threads(cores.div_ceil(3)));
        Ok(Ocr { detect: load(DETECT)?, recognise, classes, pools, background })
    }

    /// How much to resize a window before looking for text in it.
    pub fn detection_scale(width: u32, height: u32) -> f32 {
        let (w, h) = (width as f32, height as f32);
        (MIN_SIDE / w.min(h)).clamp(1.0, 2.0).min(MAX_SIDE / w.max(h))
    }

    /// The finest scale that keeps finding text in a picture of this size quick.
    /// On a large picture it misses only the smallest text.
    pub fn quick_scale(width: u32, height: u32) -> f32 {
        const PIXELS: f32 = 300_000.0;
        (PIXELS / (width * height).max(1) as f32).sqrt().max(0.4).min(Ocr::detection_scale(width, height))
    }

    /// Finds the rectangles that contain a line of text, top to bottom.
    /// `background` leaves most of the processor to other work.
    pub fn find_lines(&self, image: &RgbImage, scale: f32, background: bool) -> Result<Vec<Rect>> {
        let (w, h) = (image.width() as f32, image.height() as f32);
        if w < 16.0 || h < 16.0 {
            return Ok(Vec::new());
        }
        let round = |v: f32| ((v * scale / 32.0).round().max(1.0) * 32.0) as u32;
        let (dw, dh) = (round(w), round(h));
        let resized = imageops::resize(image, dw, dh, imageops::FilterType::Triangle);
        let mut options = RunOptions::default();
        options.thread_pool = background.then(|| self.background.clone());
        let output: NdTensor<f32, 4> =
            self.detect.run_one(to_tensor(&resized).into(), Some(options))?.try_into()?;
        let output = output.to_contiguous();
        let map = output.data();
        let (sx, sy) = (w / dw as f32, h / dh as f32);
        let mut rects: Vec<Rect> = text_regions(map, dw as usize, dh as usize)
            .into_iter()
            .map(|r| {
                let x = (r.x * sx).clamp(0.0, w - 1.0);
                let y = (r.y * sy).clamp(0.0, h - 1.0);
                Rect { x, y, w: (r.right() * sx).min(w) - x, h: (r.bottom() * sy).min(h) - y }
            })
            .filter(|r| r.w >= 6.0 && r.h >= 6.0)
            .collect();
        rects.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
        Ok(rects)
    }

    pub fn lines_at_once(&self) -> usize {
        self.pools.len()
    }

    /// Reads several lines at once, one per processor core. That is about twice
    /// as fast as giving every core to one line at a time.
    pub fn read_lines(&self, image: &RgbImage, rects: &[Rect]) -> Result<Vec<Option<Line>>> {
        if rects.len() < 2 {
            return rects.iter().map(|r| self.read_line(image, *r, None)).collect();
        }
        // Longest first, so that no core is left finishing a long line alone.
        let mut order: Vec<usize> = (0..rects.len()).collect();
        let shape = |r: &Rect| r.w.max(r.h) / r.w.min(r.h).max(1.0);
        order.sort_by(|&a, &b| shape(&rects[b]).total_cmp(&shape(&rects[a])));
        let next = AtomicUsize::new(0);
        let results = Mutex::new(vec![None; rects.len()]);
        std::thread::scope(|scope| {
            let workers: Vec<_> = self.pools[..self.pools.len().min(rects.len())]
                .iter()
                .map(|pool| {
                    scope.spawn(|| -> Result<()> {
                        while let Some(&i) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let line = self.read_line(image, rects[i], Some(pool.clone()))?;
                            results.lock().unwrap()[i] = line;
                        }
                        Ok(())
                    })
                })
                .collect();
            workers.into_iter().try_for_each(|w| w.join().expect("reading a line panicked"))
        })?;
        Ok(results.into_inner().unwrap())
    }

    /// Reads one line. Returns `None` when nothing legible was found.
    pub fn read_line(&self, image: &RgbImage, rect: Rect, pool: Option<Arc<ThreadPool>>) -> Result<Option<Line>> {
        let ratio = rect.h / rect.w.max(1.0);
        if ratio > 1.8 {
            return Ok(self.read_column(image, rect, &pool)?.map(|(line, _)| line));
        }
        let row = self.read_row(image, rect, &pool)?;
        if ratio > 1.25 {
            // Two stacked characters, or one tall one: keep the better reading.
            let column = self.read_column(image, rect, &pool)?;
            return Ok(match (row, column) {
                (Some(r), Some(c)) => Some(if c.1 > r.1 { c.0 } else { r.0 }),
                (r, c) => r.or(c).map(|(line, _)| line),
            });
        }
        Ok(row.map(|(line, _)| line))
    }

    fn read_row(&self, image: &RgbImage, whole: Rect, pool: &Option<Arc<ThreadPool>>) -> Result<Option<(Line, f32)>> {
        let (rect, printed) = trim(image, whole, false);
        let Some(reading) = self.read(&crop(image, rect), pool)? else { return Ok(None) };
        let mut glyphs: Vec<Glyph> = Vec::new();
        for (ch, a, b) in place_glyphs(&reading.chars, rect.w, rect.h) {
            // A wide gap separates two phrases even though no space was read.
            if let Some(last) = glyphs.last().map(|g| g.rect)
                && rect.x + a - last.right() > rect.h * 0.5
            {
                let space = Rect { x: last.right(), w: rect.x + a - last.right(), ..last };
                glyphs.push(Glyph { ch: '\u{3000}', rect: space });
            }
            glyphs.push(Glyph { ch, rect: Rect { x: rect.x + a, y: rect.y, w: b - a, h: rect.h } });
        }
        Ok(Some((Line { rect, vertical: false, glyphs, printed, confidence: reading.confidence }, reading.confidence)))
    }

    /// Reads vertical text by laying the characters of the column side by side.
    fn read_column(&self, image: &RgbImage, whole: Rect, pool: &Option<Arc<ThreadPool>>) -> Result<Option<(Line, f32)>> {
        let (rect, printed) = trim(image, whole, true);
        let column = crop(image, rect);
        let mut best: Option<(Reading, Vec<(u32, u32)>)> = None;
        // Where the characters touch, the spacing is a guess. Try the next
        // likely ones and keep whichever reads most clearly.
        for cells in split_column(&column) {
            if let Some(reading) = self.read_cells(&column, &cells, pool)?
                && best.as_ref().is_none_or(|(b, _)| reading.confidence > b.confidence)
            {
                let clear = reading.confidence > 0.93;
                best = Some((reading, cells));
                if clear {
                    break;
                }
            }
        }
        let Some((reading, cells)) = best else { return Ok(None) };
        let mut glyphs: Vec<Glyph> = Vec::new();
        for (ch, centre) in reading.chars {
            let i = ((centre * cells.len() as f32) as usize).min(cells.len() - 1);
            let (top, bottom) = cells[i];
            let cell = Rect { x: rect.x, y: rect.y + top as f32, w: rect.w, h: (bottom - top) as f32 };
            let after_katakana = glyphs.last().is_some_and(|g| matches!(g.ch, 'ァ'..='ー'));
            let ch = match ch {
                // Alone in a cell, small kana look like their full-sized twins.
                ch if let Some((small, full)) = kana_pair(ch) => {
                    let share = widest_ink(&column, top, bottom) / rect.w.min((bottom - top) as f32);
                    if share < 0.755 { small } else { full }
                }
                // The long vowel mark is drawn as a vertical bar in columns.
                '|' | '｜' | 'l' | 'I' | '1' | '１' | '!' | '！' if after_katakana => 'ー',
                // Punctuation sits in a corner of its cell and looks like a tick.
                '`' | '\'' | ',' | '，' => '、',
                ':' | '：' => '…',
                ch => ch,
            };
            glyphs.push(Glyph { ch, rect: cell });
        }
        Ok(Some((Line { rect, vertical: true, glyphs, printed, confidence: reading.confidence }, reading.confidence)))
    }

    fn read_cells(&self, column: &RgbImage, cells: &[(u32, u32)], pool: &Option<Arc<ThreadPool>>) -> Result<Option<Reading>> {
        let tallest = cells.iter().map(|(a, b)| b - a).max().unwrap_or(1);
        let size = column.width().max(tallest);
        let paper = image::Rgb(crate::colour::background(column));
        let mut strip = RgbImage::from_pixel(size * cells.len() as u32, size, paper);
        for (i, &(top, bottom)) in cells.iter().enumerate() {
            let cell = imageops::crop_imm(column, 0, top, column.width(), bottom - top).to_image();
            let x = i as u32 * size + (size - column.width()) / 2;
            imageops::replace(&mut strip, &cell, x as i64, ((size - (bottom - top)) / 2) as i64);
        }
        self.read(&strip, pool)
    }

    fn read(&self, crop: &RgbImage, pool: &Option<Arc<ThreadPool>>) -> Result<Option<Reading>> {
        let ratio = crop.width() as f32 / crop.height().max(1) as f32;
        // Very long lines are unusual on screen; the cap bounds the work.
        let width = ((LINE_HEIGHT as f32 * ratio / 8.0).ceil() * 8.0).clamp(48.0, 3200.0) as u32;
        let resized = imageops::resize(crop, width, LINE_HEIGHT, imageops::FilterType::Triangle);
        let mut options = RunOptions::default();
        options.thread_pool = pool.clone();
        let output: NdTensor<f32, 3> =
            self.recognise.run_one(to_tensor(&resized).into(), Some(options))?.try_into()?;
        let [_, steps, classes] = output.shape();
        let output = output.to_contiguous();
        let mut chars: Vec<(char, f32)> = Vec::new();
        let (mut confidence, mut previous, mut run_start) = (0.0, 0, 0);
        for (step, scores) in output.data().chunks_exact(classes).enumerate() {
            let mut best = (0, '\0', f32::MIN);
            for &(class, ch) in &self.classes {
                if scores[class] > best.2 {
                    best = (class, ch, scores[class]);
                }
            }
            let (class, ch, score) = best;
            let centre = |from: usize| ((from + step) as f32 / 2.0 + 0.5) / steps as f32;
            if class != 0 {
                if class != previous {
                    run_start = step;
                    confidence += score;
                    chars.push((ch, centre(step)));
                } else if let Some(last) = chars.last_mut() {
                    last.1 = centre(run_start);
                }
            }
            previous = class;
        }
        confidence /= chars.len().max(1) as f32;
        Ok((!chars.is_empty() && confidence >= 0.6).then_some(Reading { chars, confidence }))
    }
}

/// Trims a line to its own text and returns where furigana is already printed
/// beside it: above rows, and to the right of columns. Slivers of neighbouring
/// lines go too, because they confuse the reading.
fn trim(image: &RgbImage, found: Rect, vertical: bool) -> (Rect, Vec<Rect>) {
    // The furigana is often only half inside the rectangle that was found.
    let rect = if vertical {
        Rect { w: (found.w * 1.25).min(image.width() as f32 - found.x), ..found }
    } else {
        let y = (found.y - found.h * 0.25).max(0.0);
        Rect { y, h: found.bottom() - y, ..found }
    };
    let picture = crop(image, rect);
    let (across, along) = if vertical { picture.dimensions() } else { (picture.height(), picture.width()) };
    let background = crate::colour::background(&picture);
    // Position 0 is the side away from the furigana.
    let ink = |a: u32, l: u32| {
        let (x, y) = if vertical { (a, l) } else { (l, across - 1 - a) };
        crate::colour::distance(picture.get_pixel(x, y).0, background) > 90.0
    };
    // Strips of ink that run along the line. The widest one is the text.
    let mut strips: Vec<(u32, u32)> = Vec::new();
    for a in 0..across {
        if (0..along).filter(|&l| ink(a, l)).count() as f32 > along as f32 * 0.012 {
            match strips.last_mut() {
                Some(strip) if strip.1 == a => strip.1 = a + 1,
                _ => strips.push((a, a + 1)),
            }
        }
    }
    // Only what lies inside the rectangle that was found counts as text.
    let inside = if vertical { found.w } else { found.h }.min(across as f32) as u32;
    let Some(main) = (0..strips.len()).max_by_key(|&i| strips[i].1.min(inside).saturating_sub(strips[i].0)) else {
        return (found, Vec::new());
    };
    let (from, to) = strips[main];
    let body = (to - from) as f32;
    if from >= inside || body < inside as f32 * 0.4 || (along as f32) < body * 1.5 {
        return (found, Vec::new());
    }
    let before = main.checked_sub(1).map_or(0, |i| strips[i].1);
    let after = strips.get(main + 1).map_or(across, |s| s.0);
    let margin = body * 0.2;
    let low = (from as f32 - margin).max(if main == 0 { 0.0 } else { (before + from) as f32 / 2.0 });
    let high = (to as f32 + margin).min(inside.max(to) as f32).min(if after == across { across as f32 } else { (after + to) as f32 / 2.0 });

    // Ink that runs off the edge belongs to the next line, not to furigana.
    let extra = strips.get(main + 1).filter(|s| {
        let width = (s.1 - s.0) as f32;
        s.1 < across && width > body * 0.2 && width < body * 0.7
    });
    let printed = extra.map_or_else(Vec::new, |&(start, end)| {
        let gap = (body * 0.4) as u32;
        let mut spans: Vec<(u32, u32)> = Vec::new();
        for l in (0..along).filter(|&l| (start..end).any(|a| ink(a, l))) {
            match spans.last_mut() {
                Some(span) if l - span.1 <= gap => span.1 = l,
                _ => spans.push((l, l)),
            }
        }
        let width = (end - start) as f32;
        spans
            .into_iter()
            .map(|(first, last)| {
                let (first, length) = (first as f32, (last + 1 - first) as f32);
                if vertical {
                    Rect { x: rect.x + start as f32, y: rect.y + first, w: width, h: length }
                } else {
                    Rect { x: rect.x + first, y: rect.y + (across - end) as f32, w: length, h: width }
                }
            })
            .collect()
    });
    let main = if vertical {
        Rect { x: rect.x + low, w: high - low, ..rect }
    } else {
        Rect { y: rect.y + across as f32 - high, h: high - low, ..rect }
    };
    (main, printed)
}

/// Turns character centres into the span each character covers.
fn place_glyphs(chars: &[(char, f32)], width: f32, height: f32) -> Vec<(char, f32, f32)> {
    let centre = |i: usize| chars[i].1 * width;
    // Full-width characters are roughly as wide as the text is tall. The
    // detected box adds a margin, so use the typical spacing when it is known.
    let mut gaps: Vec<f32> = (1..chars.len())
        .filter(|&i| chars[i].0 > '\u{2E80}' && chars[i - 1].0 > '\u{2E80}')
        .map(|i| centre(i) - centre(i - 1))
        .collect();
    gaps.sort_by(f32::total_cmp);
    let pitch = gaps.get(gaps.len() / 2).copied().unwrap_or(height * 0.8).min(height * 1.3);
    (0..chars.len())
        .map(|i| {
            let half = if chars[i].0 > '\u{2E80}' { pitch / 2.0 } else { pitch / 4.0 };
            let (mut a, mut b) = (centre(i) - half, centre(i) + half);
            if i > 0 {
                a = a.max((centre(i - 1) + centre(i)) / 2.0 - pitch * 0.1);
            }
            if i + 1 < chars.len() {
                b = b.min((centre(i) + centre(i + 1)) / 2.0 + pitch * 0.1);
            }
            (chars[i].0, a.max(0.0), b.min(width).max(a.max(0.0) + 1.0))
        })
        .collect()
}

pub fn crop(image: &RgbImage, r: Rect) -> RgbImage {
    let (x, y) = (r.x.max(0.0) as u32, r.y.max(0.0) as u32);
    let w = (r.w.ceil() as u32).min(image.width().saturating_sub(x)).max(1);
    let h = (r.h.ceil() as u32).min(image.height().saturating_sub(y)).max(1);
    imageops::crop_imm(image, x, y, w, h).to_image()
}

/// Channels-first BGR scaled to -1..1, which both models expect.
fn to_tensor(image: &RgbImage) -> NdTensor<f32, 4> {
    let (w, h) = (image.width() as usize, image.height() as usize);
    let mut data = vec![0.0f32; 3 * w * h];
    let (blue, rest) = data.split_at_mut(w * h);
    let (green, red) = rest.split_at_mut(w * h);
    for (i, p) in image.as_raw().as_chunks::<3>().0.iter().enumerate() {
        red[i] = p[0] as f32 / 127.5 - 1.0;
        green[i] = p[1] as f32 / 127.5 - 1.0;
        blue[i] = p[2] as f32 / 127.5 - 1.0;
    }
    NdTensor::from_data([1, 3, h, w], data)
}

/// Groups the pixels the detector marked as text and grows each group back to
/// the full text size (the detector predicts a shrunken core of every line).
fn text_regions(map: &[f32], w: usize, h: usize) -> Vec<Rect> {
    const PIXEL: f32 = 0.3;
    const REGION: f32 = 0.5;
    const GROW: f32 = 1.6;
    let mut seen = vec![false; w * h];
    let mut stack = Vec::new();
    let mut out = Vec::new();
    for start in 0..w * h {
        if seen[start] || map[start] <= PIXEL {
            continue;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
        let (mut sum, mut count) = (0.0, 0);
        seen[start] = true;
        stack.push(start);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            sum += map[i];
            count += 1;
            for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let n = ny * w + nx;
                    if !seen[n] && map[n] > PIXEL {
                        seen[n] = true;
                        stack.push(n);
                    }
                }
            }
        }
        let (rw, rh) = ((x1 - x0 + 1) as f32, (y1 - y0 + 1) as f32);
        if rw.min(rh) < 3.0 || sum / (count as f32) < REGION {
            continue;
        }
        let grow = rw * rh * GROW / (2.0 * (rw + rh));
        out.push(Rect {
            x: x0 as f32 - grow,
            y: y0 as f32 - grow,
            w: rw + 2.0 * grow,
            h: rh + 2.0 * grow,
        });
    }
    out
}

/// The small and full-sized forms of kana that differ only in size.
fn kana_pair(ch: char) -> Option<(char, char)> {
    const PAIRS: [(char, char); 8] = [
        ('っ', 'つ'), ('ゃ', 'や'), ('ゅ', 'ゆ'), ('ょ', 'よ'), ('ッ', 'ツ'), ('ャ', 'ヤ'), ('ュ', 'ユ'), ('ョ', 'ヨ'),
    ];
    PAIRS.into_iter().find(|&(small, full)| ch == small || ch == full)
}

/// The larger side of the ink between two rows of a column.
fn widest_ink(column: &RgbImage, top: u32, bottom: u32) -> f32 {
    let background = crate::colour::background(column);
    let (mut x, mut y) = ((u32::MAX, 0), (u32::MAX, 0));
    for (cx, cy) in (top..bottom).flat_map(|cy| (0..column.width()).map(move |cx| (cx, cy))) {
        if crate::colour::distance(column.get_pixel(cx, cy).0, background) > 90.0 {
            x = (x.0.min(cx), x.1.max(cx));
            y = (y.0.min(cy), y.1.max(cy));
        }
    }
    if x.0 > x.1 { 0.0 } else { (x.1 - x.0).max(y.1 - y.0) as f32 + 1.0 }
}

/// Splits a vertical column into one cell per character and returns the likely
/// ways to do so, best first. Columns are set with an even pitch, so this looks
/// for the pitch and start whose cuts cross the least ink.
fn split_column(crop: &RgbImage) -> Vec<Vec<(u32, u32)>> {
    let (w, h) = crop.dimensions();
    let background = crate::colour::background(crop);
    let is_ink = |x: u32, y: u32| crate::colour::distance(crop.get_pixel(x, y).0, background) > 90.0;
    let rows: Vec<f32> = (0..h).map(|y| (0..w).filter(|&x| is_ink(x, y)).count() as f32 / w as f32).collect();
    let columns: Vec<u32> = (0..w).filter(|&x| (0..h).any(|y| is_ink(x, y))).collect();
    let (Some(first), Some(last)) = (rows.iter().position(|&r| r > 0.0), rows.iter().rposition(|&r| r > 0.0))
    else {
        return vec![vec![(0, h)]];
    };
    let (first, last) = (first as f32, last as f32 + 1.0);
    let ink_width = (columns[columns.len() - 1] - columns[0] + 1) as f32;

    let cuts = |start: f32, pitch: f32| {
        (0..).map(move |i| start + pitch * i as f32).take_while(move |&y| y < last + pitch)
    };
    // The best (score, start, pitch) for each number of characters.
    let mut best: Vec<(usize, (f32, f32, f32))> = Vec::new();
    for p in 0..85 {
        let pitch = ink_width * (0.80 + p as f32 * 0.01);
        for s in 0..24 {
            let start = first - pitch * s as f32 / 24.0;
            let (mut crossed, mut count) = (0.0, 0.0);
            for y in cuts(start, pitch) {
                crossed += rows.get(y.round() as usize).copied().unwrap_or(0.0);
                count += 1.0;
            }
            let score = crossed / count + (pitch / ink_width - 1.05).abs() * 0.08;
            let number = ((last - start) / pitch).ceil() as usize;
            match best.iter_mut().find(|(n, _)| *n == number) {
                Some((_, found)) if score < found.0 => *found = (score, start, pitch),
                Some(_) => {}
                None => best.push((number, (score, start, pitch))),
            }
        }
    }
    best.sort_by(|a, b| a.1.0.total_cmp(&b.1.0));
    best.truncate(4);
    let cells = |(_, start, pitch): (f32, f32, f32)| -> Vec<(u32, u32)> {
        cuts(start, pitch)
            .map(|top| (top.round().max(0.0) as u32, ((top + pitch).round().max(0.0) as u32).min(h)))
            .filter(|&(a, b)| b > a && rows[a as usize..b as usize].iter().any(|&r| r > 0.0))
            .collect()
    };
    best.into_iter().map(|(_, found)| cells(found)).filter(|c| !c.is_empty()).collect()
}

/// Reads one string from an ONNX file's `metadata_props` (field 14 of the model).
fn metadata_value(model: &'static [u8], wanted: &str) -> Option<&'static str> {
    fn varint(b: &mut &[u8]) -> Option<u64> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = b.split_first()?;
            *b = rest;
            value |= u64::from(byte & 0x7F) << shift;
            if byte < 0x80 {
                return Some(value);
            }
        }
        None
    }
    fn fields(mut b: &'static [u8]) -> impl Iterator<Item = (u64, &'static [u8])> {
        std::iter::from_fn(move || {
            loop {
                let tag = varint(&mut b)?;
                let len = match tag & 7 {
                    0 => {
                        varint(&mut b)?;
                        continue;
                    }
                    1 => 8,
                    2 => varint(&mut b)? as usize,
                    5 => 4,
                    _ => return None,
                };
                let (value, rest) = b.split_at_checked(len)?;
                b = rest;
                return Some((tag >> 3, value));
            }
        })
    }
    fields(model).filter(|(n, _)| *n == 14).find_map(|(_, entry)| {
        let text = |n| fields(entry).find(|(f, _)| *f == n).and_then(|(_, v)| std::str::from_utf8(v).ok());
        (text(1)? == wanted).then(|| text(2)).flatten()
    })
}

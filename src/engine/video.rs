//! Reading text over moving pictures: films, streams and games in motion.
//!
//! The picture never settles there, so waiting for that would take forever and
//! comparing pictures would see changes everywhere. Instead the letters are
//! followed by their own colours. A line of subtitles is read once when it
//! appears, and keeps its furigana unchanged until its letters are gone.

use super::*;
use crate::ink::{Mask, Paint, Trace, paint_in};
use crate::ocr::Glyph;
use crate::subtitles::{Recognised, Timeline};
use crate::text::is_kanji;

/// Pause between searches of the whole picture for text in new places.
const SCAN: Duration = Duration::from_millis(1200);
/// The same while no subtitle has been seen yet.
const SCAN_FIRST: Duration = Duration::from_millis(350);
/// When a new line is read a second time, in case it was still fading in.
const READ_AGAIN: Duration = Duration::from_millis(350);
/// How long places with other text are kept clear after it was last seen.
const REMEMBER: Duration = Duration::from_secs(12);
/// Least confidence for text without a subtitle file to compare it with.
const SURE: f32 = 0.78;

/// Age of the picture that is compared with the current one to see what moves.
const EARLIER: Duration = Duration::from_millis(120);

/// What is known about a line of letters over a moving picture.
#[derive(Clone)]
pub(super) struct Over {
    pub ink: Rect,
    paint: Paint,
    trace: Trace,
    /// Looks in a row at which it seemed to be gone.
    missing: u32,
    read_again: bool,
    /// The picture around it moves, so it is not just a part of the page
    /// that the film is on.
    in_film: bool,
}

#[derive(Default)]
pub(super) struct Video {
    /// How subtitles have looked so far.
    paint: Option<Paint>,
    /// Usual height of their letters, and distance from one to the next.
    size: Option<f32>,
    pitch: Option<f32>,
    /// Where they appear.
    band: Option<Rect>,
    previous: Option<Mask>,
    /// Pictures from a moment ago, to see where the film is.
    recent: Option<(Arc<RgbImage>, Instant)>,
    earlier: Option<(Arc<RgbImage>, Instant)>,
    /// Things in the band that look like letters but are not.
    ignored: Option<Mask>,
    /// Whether `band` is in the film itself.
    in_film: bool,
    /// Text that gets no furigana, such as subtitles in another language, and
    /// when it was last seen.
    others: Vec<(Rect, Instant)>,
    scan: Option<Scan>,
    /// Whether everything on screen was searched since the film began. Text
    /// that turns up later may be a subtitle even if nothing moves around it.
    scanned: bool,
    next_scan: Option<Instant>,
    pub timeline: Option<Timeline>,
}

struct Scan {
    image: Arc<RgbImage>,
    found: Receiver<Result<Vec<Rect>>>,
}

impl Video {
    /// Forgets what was on screen, but not how the subtitles look.
    pub fn restart(&mut self) {
        self.previous = None;
        self.recent = None;
        self.earlier = None;
        self.ignored = None;
        self.others.clear();
        self.scan = None;
        self.scanned = false;
        self.next_scan = None;
    }

    /// Places that other text is in, or was a moment ago: the next subtitle in
    /// another language will most likely be there too.
    pub fn other_text(&self) -> impl Iterator<Item = Rect> {
        self.others.iter().filter(|(_, seen)| seen.elapsed() < REMEMBER).map(|(rect, _)| *rect)
    }

    fn keep_clear(&mut self, rect: Rect) {
        self.others.retain(|(old, seen)| seen.elapsed() < REMEMBER && overlap(old, &rect) < 0.5);
        self.others.push((rect, Instant::now()));
    }

    pub fn is_scanning(&self) -> bool {
        self.scan.is_some()
    }

    /// Whether subtitles were seen before in this window.
    pub fn is_known(&self) -> bool {
        self.band.is_some()
    }
}

fn now() -> f64 {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64()
}

fn is_japanese(line: &Line) -> bool {
    line.glyphs.iter().any(|g| is_kanji(g.ch) || ('ぁ'..='ヺ').contains(&g.ch))
}

impl Reader {
    /// Looks at the next picture of a film. `progress` is called when there are
    /// new marks before everything is done. Returns whether marks changed.
    pub(super) fn watch_film(
        &mut self,
        image: &Arc<RgbImage>,
        source: &str,
        mut progress: impl FnMut(&Reader),
    ) -> Result<bool> {
        if self.video.recent.as_ref().is_none_or(|(_, at)| at.elapsed() > EARLIER) {
            self.video.earlier = self.video.recent.replace((image.clone(), Instant::now()));
        }
        let mut changed = self.drop_vanished(image);
        if changed {
            self.annotate(image, source);
            progress(self);
        }
        if let (Some(band), Some(paint), Some(size)) = (self.video.band, self.video.paint, self.video.size) {
            let mask = Mask::new(image, band, paint);
            // Letters stay where they are from one picture to the next.
            let mut fresh = mask.clone();
            if let Some(previous) = &self.video.previous {
                fresh = fresh.and(previous);
            }
            if let Some(ignored) = self.video.ignored.take() {
                let ignored = ignored.and(&mask);
                fresh = fresh.without(&ignored);
                self.video.ignored = Some(ignored);
            }
            // A subtitle that was read ahead needs no such wait.
            let mut soon = match &self.video.ignored {
                Some(ignored) if self.video.timeline.is_some() => mask.clone().without(ignored),
                _ => fresh.clone(),
            };
            for ink in self.lines.iter().map(|k| k.over.as_ref().map_or(k.line.rect, |o| o.ink)) {
                fresh.erase(&grow(ink, size * 0.12));
                soon.erase(&grow(ink, size * 0.12));
            }
            let first_look = self.video.previous.replace(mask).is_none();
            if soon.count() as f32 > size * size * 0.2 {
                let boxes = soon.lines(size);
                if self.due(&boxes, now()).is_some() {
                    self.read_subtitle(image, source, boxes, &mut progress)?;
                    return Ok(true);
                }
            }
            if !first_look && fresh.count() as f32 > size * size * 0.2 {
                let mut boxes = fresh.lines(size);
                // Scraps left over from a line that was already read.
                boxes.retain(|b| {
                    let covered = |k: &KnownLine| {
                        let ink = k.over.as_ref().map_or(k.line.rect, |o| o.ink);
                        let w = b.right().min(ink.right()) - b.x.max(ink.x);
                        let h = b.bottom().min(ink.bottom()) - b.y.max(ink.y);
                        w.max(0.0) * h.max(0.0) > b.w * b.h * 0.3
                    };
                    !self.lines.iter().any(covered)
                });
                if !boxes.is_empty() {
                    if self.read_subtitle(image, source, boxes, &mut progress)? {
                        changed = true;
                    } else {
                        self.video.ignored = Some(match self.video.ignored.take() {
                            Some(ignored) => ignored.or(&fresh),
                            None => fresh,
                        });
                    }
                }
            }
        }
        changed |= self.read_again(image, source)?;
        changed |= self.scan(image, source)?;
        Ok(changed)
    }

    /// Removes lines whose letters are gone.
    fn drop_vanished(&mut self, image: &RgbImage) -> bool {
        let before = self.lines.len();
        self.lines.retain_mut(|k| match &mut k.over {
            Some(over) => {
                let share = over.trace.share(image);
                over.missing = if share > 0.8 { 0 } else { over.missing + 1 };
                // Compression can blur letters for a moment.
                over.missing < if share < 0.55 { 1 } else { 3 }
            }
            None => looks_alike(&k.look, &look(image, k.line.rect), 12),
        });
        self.lines.len() != before
    }

    /// Reads new letters in the place where subtitles appear. Returns whether
    /// they were text.
    fn read_subtitle(
        &mut self,
        image: &RgbImage,
        source: &str,
        mut boxes: Vec<Rect>,
        progress: &mut impl FnMut(&Reader),
    ) -> Result<bool> {
        let Some(size) = self.video.size else { return Ok(false) };
        // Text that is being typed out grows; read all of it again.
        let mut grown = Vec::new();
        for ink in &mut boxes {
            for (i, k) in self.lines.iter().enumerate() {
                let Some(old) = k.over.as_ref().map(|o| o.ink).filter(|_| !k.line.vertical) else { continue };
                let gap = (ink.x - old.right()).max(old.x - ink.right());
                let shared = ink.bottom().min(old.bottom()) - ink.y.max(old.y);
                if gap < size * 1.5 && shared > ink.h.min(old.h) * 0.5 {
                    *ink = ink.union(&old);
                    grown.push(i);
                }
            }
        }
        let time = now();
        let guessed = grown.is_empty() && self.guess(image, source, &boxes, time);
        if guessed {
            progress(self);
        }
        let rects: Vec<Rect> = boxes
            .iter()
            .map(|b| {
                let (x, y) = ((b.x - size * 0.3).max(0.0), (b.y - size * 0.2).max(0.0));
                Rect {
                    x,
                    y,
                    w: (b.right() + size * 0.3).min(image.width() as f32) - x,
                    h: (b.bottom() + size * 0.2).min(image.height() as f32) - y,
                }
            })
            .collect();
        let read = self.ocr.read_lines(image, &rects)?;
        let mut fresh = Vec::new();
        for (ink, line) in boxes.iter().zip(read) {
            match line.and_then(|line| self.over_picture(image, line, *ink, time)) {
                Some(known) => fresh.push(known),
                None => self.video.keep_clear(*ink),
            }
        }
        if fresh.is_empty() {
            return Ok(guessed);
        }
        let mut index = 0;
        self.lines.retain(|_| {
            index += 1;
            !grown.contains(&(index - 1))
        });
        for known in fresh {
            let same = self.lines.iter().position(|k| {
                k.over.is_some() && overlap(&k.line.rect, &known.line.rect) > 0.5
            });
            match same {
                // The guess was right: leave its furigana where it is.
                Some(i) if self.lines[i].line.text() == known.line.text() => {}
                Some(i) => self.lines[i] = KnownLine { other_side: self.lines[i].other_side, ..known },
                None => self.lines.push(known),
            }
        }
        self.learn(image);
        self.annotate(image, source);
        Ok(true)
    }

    /// The subtitle that is due, if the letters on screen are exactly as wide
    /// as it would be.
    fn due(&self, boxes: &[Rect], time: f64) -> Option<usize> {
        let (timeline, pitch) = (self.video.timeline.as_ref()?, self.video.pitch?);
        let mut boxes = boxes.to_vec();
        boxes.sort_by(|a, b| a.y.total_cmp(&b.y));
        let fits = |&cue: &usize| {
            let lines = &timeline.library.cues[cue].lines;
            lines.len() == boxes.len()
                && lines.iter().zip(&boxes).all(|(line, ink)| {
                    let line: Vec<char> = line.chars().collect();
                    (width(&line) * pitch - ink.w).abs() < pitch * 0.4 + ink.w * 0.03
                })
        };
        // A line that is as wide by chance, such as the same in another
        // language, is not the subtitle that was already found.
        let shown = |&cue: &usize| self.lines.iter().any(|k| k.cue == Some(cue));
        timeline.expected(time).into_iter().filter(|cue| !shown(cue)).find(fits)
    }

    /// Places the subtitle that is due without reading it.
    fn guess(&mut self, image: &RgbImage, source: &str, boxes: &[Rect], time: f64) -> bool {
        let (Some(cue), Some(timeline), Some(paint)) =
            (self.due(boxes, time), &self.video.timeline, self.video.paint)
        else {
            return false;
        };
        let mut boxes = boxes.to_vec();
        boxes.sort_by(|a, b| a.y.total_cmp(&b.y));
        let lines: Vec<Vec<char>> =
            timeline.library.cues[cue].lines.iter().map(|l| l.chars().collect()).collect();
        let mut placed = Vec::new();
        for (text, ink) in lines.iter().zip(boxes) {
            let ink = self.steady(image, ink, paint);
            let Some(trace) = Trace::new(image, ink, paint) else { return false };
            let line = Line {
                rect: ink,
                vertical: false,
                glyphs: spread(text, ink),
                printed: Vec::new(),
                confidence: 1.0,
            };
            placed.push(KnownLine {
                look: Vec::new(),
                line,
                read_at: Instant::now(),
                logged: false,
                over: Some(Over { ink, paint, trace, missing: 0, read_again: false, in_film: self.video.in_film }),
                cue: Some(cue),
                other_side: false,
            });
        }
        self.lines.extend(placed);
        self.annotate(image, source);
        true
    }

    /// Prepares a line that was just read for following it. `None` if it is
    /// not text after all.
    fn over_picture(&mut self, image: &RgbImage, mut line: Line, ink: Rect, time: f64) -> Option<KnownLine> {
        let read: Vec<char> = line.glyphs.iter().map(|g| g.ch).collect();
        let recognised = self.video.timeline.as_ref().and_then(|t| t.recognise(&read, time));
        if recognised.is_none() && (line.confidence < SURE || !is_japanese(&line)) {
            return None;
        }
        let paint = match self.video.paint {
            Some(paint) if Trace::new(image, ink, paint).is_some() => paint,
            _ => paint_in(image, grow(ink, 2.0))?,
        };
        let trace = Trace::new(image, ink, paint)?;
        let mut cue = None;
        if let Some(Recognised { cue: found, text }) = recognised {
            line.glyphs = replace_text(&line.glyphs, &text);
            if let Some(timeline) = &mut self.video.timeline {
                timeline.seen(found, time);
            }
            cue = Some(found);
        }
        let ink = if line.vertical { ink } else { self.steady(image, ink, paint) };
        if !line.vertical {
            // Even spacing is steadier than measured positions, where it fits.
            let text: Vec<char> = line.glyphs.iter().map(|g| g.ch).collect();
            let even = spread(&text, ink);
            let middle = |g: &Glyph| g.rect.x + g.rect.w / 2.0;
            if even.iter().zip(&line.glyphs).all(|(a, b)| (middle(a) - middle(b)).abs() < ink.h * 0.55) {
                line.glyphs = even;
            }
            line.rect = ink;
        }
        let earlier = self.video.earlier.as_ref().filter(|(e, _)| e.dimensions() == image.dimensions());
        let in_film = cue.is_some() || earlier.is_none_or(|(earlier, _)| stirs(earlier, image, ink));
        Some(KnownLine {
            look: Vec::new(),
            line,
            read_at: Instant::now(),
            logged: false,
            over: Some(Over { ink, paint, trace, missing: 0, read_again: cue.is_none(), in_film }),
            cue,
            other_side: false,
        })
    }

    /// Gives a line the usual height. Its letters alone are not reliable: 一
    /// is flat, and the picture behind can hide an edge.
    fn steady(&self, image: &RgbImage, ink: Rect, paint: Paint) -> Rect {
        match self.video.size {
            Some(size) if (ink.h - size).abs() < 1.5 => Rect { y: ink.bottom() - size, h: size, ..ink },
            Some(size) if (size * 0.6..size * 1.9).contains(&ink.h) => {
                let y = Mask::new(image, ink, paint).line_top(size).min(ink.bottom() - size);
                Rect { y: y.max(0.0), h: size, ..ink }
            }
            _ => ink,
        }
    }

    /// Remembers how subtitles look and where they are.
    fn learn(&mut self, image: &RgbImage) {
        let lines = self.lines.iter().filter(|k| !k.line.vertical && k.line.glyphs.len() > 2);
        // If there is other text too, the lowest is most likely the subtitle.
        let Some((over, line)) = lines
            .filter_map(|k| Some((k.over.as_ref()?, &k.line)))
            .filter(|(over, _)| over.in_film || !self.video.in_film)
            .max_by(|a, b| a.0.in_film.cmp(&b.0.in_film).then(a.0.ink.bottom().total_cmp(&b.0.ink.bottom())))
        else {
            return;
        };
        self.video.in_film = over.in_film;
        let ink = over.ink;
        let known = self.video.paint.is_some_and(|p| p.similar(&over.paint));
        if !known || self.video.size.is_none_or(|s| (s - ink.h).abs() > s * 0.3) {
            self.video.paint = Some(over.paint);
            self.video.size = Some(ink.h);
            self.video.pitch = None;
            self.video.previous = None;
            self.video.ignored = None;
        }
        let text: Vec<char> = line.glyphs.iter().map(|g| g.ch).collect();
        if width(&text) > 5.0 && text.iter().all(|c| !c.is_ascii()) {
            self.video.pitch = Some(ink.w / width(&text));
        }
        let (width, height) = (image.width() as f32, image.height() as f32);
        let (top, bottom) = ((ink.y - ink.h * 2.6).max(0.0), (ink.bottom() + ink.h * 1.8).min(height));
        let band = Rect { x: 0.0, y: top.floor(), w: width, h: bottom.ceil() - top.floor() };
        let covers = self.video.band.is_some_and(|b| {
            b.w == width && b.y <= ink.y - ink.h * 1.2 && b.bottom() >= (ink.bottom() + ink.h * 0.3).min(height)
        });
        if !covers {
            self.video.band = Some(band);
            self.video.previous = None;
            self.video.ignored = None;
        }
    }

    /// Reads new lines a second time and keeps the clearer reading.
    fn read_again(&mut self, image: &RgbImage, source: &str) -> Result<bool> {
        let due = self.lines.iter().position(|k| {
            k.over.as_ref().is_some_and(|o| o.read_again && o.missing == 0) && k.read_at.elapsed() > READ_AGAIN
        });
        let Some(i) = due else { return Ok(false) };
        let known = &mut self.lines[i];
        let Some(over) = &mut known.over else { return Ok(false) };
        over.read_again = false;
        let (ink, confidence, text) = (over.ink, known.line.confidence, known.line.text());
        let Some(line) = self.ocr.read_line(image, grow(ink, ink.h * 0.2), None)? else { return Ok(false) };
        if line.confidence <= confidence || line.text() == text {
            return Ok(false);
        }
        let Some(mut better) = self.over_picture(image, line, ink, now()) else { return Ok(false) };
        if let Some(over) = &mut better.over {
            over.read_again = false;
        }
        better.other_side = self.lines[i].other_side;
        self.lines[i] = better;
        self.annotate(image, source);
        Ok(true)
    }

    /// Searches the whole picture now and then, in the background.
    fn scan(&mut self, image: &Arc<RgbImage>, source: &str) -> Result<bool> {
        let Some(scan) = &self.video.scan else {
            if self.video.next_scan.is_none_or(|at| Instant::now() >= at) {
                let (sender, found) = channel();
                let (ocr, picture) = (self.ocr.clone(), image.clone());
                thread::spawn(move || {
                    let scale = Ocr::quick_scale(picture.width(), picture.height());
                    sender.send(ocr.find_lines(&picture, scale, true))
                });
                self.video.scan = Some(Scan { image: image.clone(), found });
            }
            return Ok(false);
        };
        let Ok(found) = scan.found.try_recv() else { return Ok(false) };
        let picture = scan.image.clone();
        self.video.scan = None;
        // With the subtitles at hand, only signs and titles are left to find.
        let pause = match (&self.video.timeline, self.video.is_known()) {
            (_, false) => SCAN_FIRST,
            (Some(_), true) => SCAN * 2,
            (None, true) => SCAN,
        };
        self.video.next_scan = Some(Instant::now() + pause);
        if picture.dimensions() != image.dimensions() {
            return Ok(false);
        }
        let new: Vec<Rect> = found?
            .into_iter()
            .filter(|r| !self.lines.iter().any(|k| overlap(&k.line.rect, r) > 0.3))
            .collect();
        let mut added = false;
        let mut others = Vec::new();
        for (rect, line) in new.iter().zip(self.ocr.read_lines(&picture, &new)?) {
            let Some(line) = line.filter(|l| is_japanese(l) && l.confidence >= SURE && !cut_off(&picture, l)) else {
                others.push(*rect);
                continue;
            };
            let in_film = stirs(&picture, image, line.rect);
            let over = (in_film || self.video.scanned).then_some(line.rect);
            let over = over.and_then(|rect| paint_in(&picture, rect)).and_then(|paint| {
                let ink = Mask::new(&picture, *rect, paint).bounds()?;
                (Trace::new(&picture, ink, paint)?.share(image) > 0.8).then_some(ink)
            });
            let known = match over {
                Some(ink) => self.over_picture(image, line, ink, now()).map(|mut known| {
                    known.over.iter_mut().for_each(|over| over.in_film = in_film);
                    known
                }),
                None => {
                    let look = look(&picture, line.rect);
                    looks_alike(&look, &super::look(image, line.rect), 12).then(|| KnownLine::new(line, look))
                }
            };
            if let Some(known) = known {
                self.lines.push(known);
                added = true;
            }
        }
        self.video.scanned = true;
        // Furigana that turn out to cover other text have to move.
        let covers = |r: &Rect| {
            let near = |k: &KnownLine| grow(k.line.rect, k.line.size() * 0.6).overlaps(r);
            self.lines.iter().any(near) && !self.video.other_text().any(|old| overlap(&old, r) > 0.5)
        };
        added |= others.iter().any(covers);
        others.into_iter().for_each(|r| self.video.keep_clear(r));
        if added {
            self.learn(image);
            self.annotate(image, source);
        }
        Ok(added)
    }
}

impl Over {
    pub fn style(&self) -> Style {
        let Paint { fill, outline } = self.paint;
        Style { text: fill, background: outline, outline: Some(outline), plain: false }
    }

    pub fn is_present(&self, image: &RgbImage) -> bool {
        self.trace.share(image) > 0.8
    }
}

/// Whether the picture around `r` changed from one image to the other. A film
/// next to the text is not enough: it must be on two sides or more.
fn stirs(before: &RgbImage, after: &RgbImage, r: Rect) -> bool {
    let margin = r.w.min(r.h) * 0.8;
    let (width, height) = (after.width() as f32, after.height() as f32);
    let sides = [
        Rect { y: r.y - margin, h: margin, ..r },
        Rect { y: r.bottom(), h: margin, ..r },
        Rect { x: r.x - margin, w: margin, ..r },
        Rect { x: r.right(), w: margin, ..r },
    ];
    let moving = |side: &&Rect| {
        let (mut changed, mut total) = (0, 0);
        for y in (side.y.max(0.0) as u32..side.bottom().clamp(0.0, height) as u32).step_by(2) {
            for x in (side.x.max(0.0) as u32..side.right().clamp(0.0, width) as u32).step_by(2) {
                let (a, b) = (before.get_pixel(x, y).0, after.get_pixel(x, y).0);
                changed += u32::from((0..3).any(|i| a[i].abs_diff(b[i]) > 8));
                total += 1;
            }
        }
        changed * 12 > total
    };
    sides.iter().filter(moving).count() >= 2
}

fn grow(r: Rect, by: f32) -> Rect {
    let (x, y) = ((r.x - by).max(0.0), (r.y - by).max(0.0));
    Rect { x, y, w: r.right() + by - x, h: r.bottom() + by - y }
}

/// How much room a character takes, as a share of a full-width one.
fn advance(c: char) -> f32 {
    if c.is_ascii() || ('｡'..='ﾟ').contains(&c) { 0.55 } else { 1.0 }
}

/// Empty room before the first and after the last letter.
fn margins(text: &[char]) -> (f32, f32) {
    let left = match text.first() {
        Some('「' | '『' | '（' | '【' | '〈' | '《' | '［') => 0.52,
        _ => 0.05,
    };
    let right = match text.last() {
        Some('。' | '、' | '」' | '』' | '）' | '】' | '〉' | '》' | '］') => 0.55,
        Some('！' | '？') => 0.3,
        _ => 0.05,
    };
    (left, right)
}

/// Width of the visible part of a text, in full-width characters.
fn width(text: &[char]) -> f32 {
    let (left, right) = margins(text);
    (text.iter().map(|&c| advance(c)).sum::<f32>() - left - right).max(0.3)
}

/// Spaces a text evenly over the place where its letters are.
fn spread(text: &[char], ink: Rect) -> Vec<Glyph> {
    let unit = ink.w / width(text);
    let mut x = ink.x - margins(text).0 * unit;
    text.iter()
        .map(|&ch| {
            let rect = Rect { x, w: advance(ch) * unit, ..ink };
            x += rect.w;
            Glyph { ch, rect }
        })
        .collect()
}

/// Puts the exact text in place of what was read, with each character where
/// the one that was read for it is.
fn replace_text(read: &[Glyph], text: &[(char, Option<usize>)]) -> Vec<Glyph> {
    let rects: Vec<Option<Rect>> = text.iter().map(|(_, from)| from.map(|i| read[i].rect)).collect();
    let mut glyphs: Vec<Glyph> = Vec::new();
    for (i, &(ch, _)) in text.iter().enumerate() {
        let rect = rects[i].unwrap_or_else(|| {
            // Missed characters share the gap between their neighbours.
            let before = (0..i).rev().find_map(|j| Some((j, rects[j]?)));
            let after = (i + 1..rects.len()).find_map(|j| Some((j, rects[j]?)));
            match (before, after) {
                (Some((a, left)), Some((b, right))) => {
                    let (from, to) = (left.x + left.w / 2.0, right.x + right.w / 2.0);
                    let step = (to - from) / (b - a) as f32;
                    Rect { x: from + step * ((i - a) as f32 - 0.5), w: step.max(1.0), ..left }
                }
                (Some((a, left)), None) => Rect { x: left.x + left.w * (i - a) as f32, ..left },
                (None, Some((b, right))) => Rect { x: right.x - right.w * (b - i) as f32, ..right },
                (None, None) => Rect::default(),
            }
        });
        glyphs.push(Glyph { ch, rect });
    }
    glyphs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spaces_text_over_its_letters() {
        let text: Vec<char> = "「剣だ。".chars().collect();
        let ink = Rect { x: 100.0, y: 10.0, w: 29.3 * 2.0, h: 20.0 };
        let glyphs = spread(&text, ink);
        // The bracket and the full stop are half empty.
        let unit = ink.w / (4.0 - 0.52 - 0.55);
        assert!((glyphs[1].rect.x - (100.0 + 0.48 * unit)).abs() < 0.01);
        assert_eq!(glyphs.iter().map(|g| g.ch).collect::<Vec<_>>(), text);
    }

    #[test]
    fn fills_in_missed_characters() {
        let at = |x: f32| Rect { x, y: 0.0, w: 10.0, h: 10.0 };
        let read = [Glyph { ch: '敵', rect: at(0.0) }, Glyph { ch: '来', rect: at(20.0) }];
        let fixed = replace_text(&read, &[('敵', Some(0)), ('が', None), ('来', Some(1)), ('た', None)]);
        assert_eq!(fixed.iter().map(|g| g.rect.x).collect::<Vec<_>>(), [0.0, 10.0, 20.0, 30.0]);
    }
}

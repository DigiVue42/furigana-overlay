//! Works out how a piece of text is coloured so the furigana can match it.

use std::collections::HashMap;

use image::RgbImage;

pub type Rgb = [u8; 3];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub text: Rgb,
    pub background: Rgb,
    /// Colour of the line drawn around the letters, as in many games.
    pub outline: Option<Rgb>,
    /// The background is one plain colour, so a patch of it will blend in.
    pub plain: bool,
}

pub fn distance(a: Rgb, b: Rgb) -> f32 {
    let d = |i: usize| (a[i] as f32 - b[i] as f32).powi(2);
    // Weighted towards green, as the eye is.
    (2.0 * d(0) + 4.0 * d(1) + 3.0 * d(2)).sqrt() / 1.732
}

/// Most common colour, averaged over near-identical shades.
fn dominant(pixels: impl Iterator<Item = Rgb>) -> Option<(Rgb, f32)> {
    let mut buckets: HashMap<[u8; 3], ([u32; 3], u32)> = HashMap::new();
    let mut total = 0;
    for p in pixels {
        let bucket = buckets.entry(p.map(|v| v >> 4)).or_default();
        for i in 0..3 {
            bucket.0[i] += p[i] as u32;
        }
        bucket.1 += 1;
        total += 1;
    }
    let (sum, count) = buckets.into_values().max_by_key(|(sum, count)| (*count, *sum))?;
    Some((sum.map(|v| (v / count) as u8), count as f32 / total as f32))
}

/// Colour around the edge of a text crop.
pub fn background(crop: &RgbImage) -> Rgb {
    edge(crop).0
}

fn edge(crop: &RgbImage) -> (Rgb, f32) {
    let (w, h) = crop.dimensions();
    let row = |y: u32| (0..w).map(move |x| crop.get_pixel(x, y).0);
    let column = |x: u32| (0..h).map(move |y| crop.get_pixel(x, y).0);
    dominant(row(0).chain(row(h - 1)).chain(column(0)).chain(column(w - 1))).unwrap_or(([0; 3], 0.0))
}

pub fn style(crop: &RgbImage) -> Style {
    let (w, h) = crop.dimensions();
    let (background, _) = edge(crop);
    let ink = |x: u32, y: u32| distance(crop.get_pixel(x, y).0, background) > 70.0;

    // The middle of a stroke has the true text colour: its edges are blended
    // with the background, or carry an outline as in many games.
    let mut core = Vec::new();
    let mut any = Vec::new();
    for y in 1..h.saturating_sub(1) {
        for x in 1..w.saturating_sub(1) {
            if ink(x, y) {
                any.push(crop.get_pixel(x, y).0);
                if ink(x - 1, y) && ink(x + 1, y) && ink(x, y - 1) && ink(x, y + 1) {
                    core.push(crop.get_pixel(x, y).0);
                }
            }
        }
    }
    // The rows just above and below the text show the background alone.
    let rows = [0, 1, h.saturating_sub(2), h - 1];
    let near = rows
        .iter()
        .flat_map(|&y| (0..w).map(move |x| crop.get_pixel(x, y.min(h - 1)).0))
        .filter(|&p| distance(p, background) < 24.0)
        .count();
    let plain = near as f32 / (w * rows.len() as u32) as f32 > 0.75;

    if let Some((text, outline)) = outlined(crop, background, &ink) {
        return Style { text, background, outline: Some(outline), plain };
    }
    let source = if core.len() * 12 > any.len() { &core } else { &any };
    let fallback = if luminance(background) > 128.0 { [0; 3] } else { [255; 3] };
    // The ink that differs most from the background is the text itself; the
    // rest is the soft edge of the strokes.
    let mut by_contrast = source.clone();
    by_contrast.sort_by(|a, b| distance(*b, background).total_cmp(&distance(*a, background)));
    by_contrast.truncate((source.len() / 3).max(1));
    let text = dominant(by_contrast.into_iter()).map_or(fallback, |t| t.0);
    Style { text, background, outline: None, plain }
}

/// Recognises outlined text and returns its fill and outline colours. Of the
/// two ink colours, the outline is the one that touches the background.
fn outlined(crop: &RgbImage, background: Rgb, ink: &impl Fn(u32, u32) -> bool) -> Option<(Rgb, Rgb)> {
    let (w, h) = crop.dimensions();
    let inked: Vec<(u32, u32)> = (1..h.saturating_sub(1))
        .flat_map(|y| (1..w.saturating_sub(1)).map(move |x| (x, y)))
        .filter(|&(x, y)| ink(x, y))
        .collect();
    let colour = |&(x, y): &(u32, u32)| crop.get_pixel(x, y).0;
    let (first, _) = dominant(inked.iter().map(colour))?;
    // A shade between a colour and the background is only a soft edge.
    let between = |shade: Rgb, c: Rgb| {
        distance(shade, c) + distance(shade, background) < distance(c, background) * 1.3
    };
    let separate = |c: &Rgb| distance(*c, first) > 110.0 && !between(*c, first) && !between(first, *c);
    let others: Vec<Rgb> = inked.iter().map(colour).filter(separate).collect();
    if others.len() * 8 < inked.len() {
        return None;
    }
    let (second, _) = dominant(others.into_iter())?;
    let exposed = |target: Rgb| {
        let (mut touching, mut total) = (0, 0);
        for p in inked.iter().filter(|p| distance(colour(p), target) < 60.0) {
            let (x, y) = *p;
            total += 1;
            // Look two pixels away, past the soft edge.
            let beside = [(x.saturating_sub(2), y), ((x + 2).min(w - 1), y), (x, y.saturating_sub(2)), (x, (y + 2).min(h - 1))];
            touching += u32::from(beside.iter().any(|p| distance(colour(p), background) < 24.0));
        }
        touching as f32 / total.max(1) as f32
    };
    let (a, b) = (exposed(first), exposed(second));
    if a.max(b) < 2.0 * a.min(b) {
        return None;
    }
    Some(if b < a { (second, first) } else { (first, second) })
}

pub fn luminance(c: Rgb) -> f32 {
    0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strokes(text: Rgb, background: Rgb) -> RgbImage {
        RgbImage::from_fn(60, 30, |x, y| {
            let inside = (5..25).contains(&y) && x % 12 >= 5 && x % 12 < 9;
            image::Rgb(if inside { text } else { background })
        })
    }

    #[test]
    fn prefers_the_fill_of_outlined_text() {
        let image = RgbImage::from_fn(80, 40, |x, y| {
            let (dx, dy) = ((x % 20) as i32 - 10, y as i32 - 20);
            image::Rgb(match (dx.abs(), dy.abs()) {
                (0..=2, 0..=12) => [255, 240, 200],
                (0..=5, 0..=15) => [0, 0, 0],
                _ => [80, (100 + y * 2) as u8, 180],
            })
        });
        let style = style(&image);
        assert_eq!((style.text, style.outline), ([255, 240, 200], Some([0, 0, 0])));
    }

    #[test]
    fn reads_text_and_background_colours() {
        for (text, background) in [([20, 20, 20], [255; 3]), ([255, 210, 80], [16, 24, 90])] {
            let style = style(&strokes(text, background));
            assert_eq!(style, Style { text, background, outline: None, plain: true });
        }
    }
}

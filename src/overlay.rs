//! The see-through, click-through window that draws furigana over the target.

use std::time::Duration;

use eframe::egui::{
    self, Align2, Color32, FontId, Painter, Pos2, Rect, Vec2, ViewportBuilder, ViewportCommand, ViewportId,
    X11WindowType, pos2, vec2,
};

use crate::colour::{Rgb, Style, luminance};
use crate::engine::{Engine, Frame, Mark, ReadAhead, Stage};
use crate::fonts;
use crate::store::{Known, Settings};

/// Tells the overlay to redraw; it is a window of its own.
pub fn refresh(ctx: &egui::Context) {
    ctx.request_repaint();
    ctx.request_repaint_of(id());
}

const TITLE: &str = "Furigana Overlay (furigana)";

fn id() -> ViewportId {
    ViewportId::from_hash_of("overlay")
}

fn colour(c: Rgb) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Shows the overlay for as long as the engine has something to draw.
pub fn show(ctx: &egui::Context, engine: &Engine) {
    let Some(bounds) = engine.state().frame.as_ref().map(|f| f.bounds) else { return };
    let scale = scale(ctx, id()).unwrap_or_else(|| ctx.pixels_per_point());
    let builder = ViewportBuilder::default()
        .with_title(TITLE)
        .with_position(pos2(bounds.x as f32, bounds.y as f32) / scale)
        .with_inner_size(vec2(bounds.w as f32, bounds.h as f32) / scale)
        .with_transparent(true)
        .with_decorations(false)
        .with_resizable(false)
        .with_has_shadow(false)
        .with_taskbar(false)
        .with_active(false)
        .with_clamp_size_to_monitor_size(false)
        .with_always_on_top()
        .with_mouse_passthrough(true)
        // Keeps X11 window managers from moving, framing or focusing it.
        .with_override_redirect(true)
        .with_window_type(X11WindowType::Notification);
    let engine = engine.clone();
    ctx.show_viewport_deferred(id(), builder, move |ui, _| {
        #[cfg(windows)]
        crate::plain::apply(TITLE);
        let state = engine.state();
        let Some(frame) = &state.frame else { return };
        keep_in_place(ui.ctx(), frame);
        draw(ui.painter(), ui.ctx().content_rect(), frame, &state.known, &state.settings);
        if draw_progress(ui.painter(), ui.ctx().content_rect(), &state.read_ahead) {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
    });
}

/// Pixels per egui point in window coordinates. macOS already reports points.
fn scale(ctx: &egui::Context, viewport: ViewportId) -> Option<f32> {
    if cfg!(target_os = "macos") {
        return Some(ctx.zoom_factor());
    }
    ctx.input(|i| i.raw.viewports.get(&viewport)?.native_pixels_per_point).map(|native| native * ctx.zoom_factor())
}

fn keep_in_place(ctx: &egui::Context, frame: &Frame) {
    let scale = scale(ctx, ctx.viewport_id()).unwrap_or_else(|| ctx.pixels_per_point());
    let want = Rect::from_min_size(
        pos2(frame.bounds.x as f32, frame.bounds.y as f32) / scale,
        vec2(frame.bounds.w as f32, frame.bounds.h as f32) / scale,
    );
    let Some(have) = ctx.input(|i| i.viewport().inner_rect) else { return };
    if (have.min - want.min).length() > 0.75 {
        ctx.send_viewport_cmd(ViewportCommand::OuterPosition(want.min));
    }
    if (have.size() - want.size()).length() > 0.75 {
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(want.size()));
    }
}

/// Draws all furigana of a frame that is shown in `area`.
pub fn draw(painter: &Painter, area: Rect, frame: &Frame, known: &Known, settings: &Settings) {
    for placed in place_all(area, frame, known, settings) {
        placed.draw(painter);
    }
}

/// Furigana with their final size, places and colours.
pub struct Placed {
    pub size: f32,
    pub kana: Vec<(char, Pos2)>,
    pub text: Rgb,
    pub outline: Option<Rgb>,
    /// What to paint behind them, and how solid.
    pub patch: Option<(Rect, Rgb, f32)>,
}

impl Placed {
    fn draw(&self, painter: &Painter) {
        if let Some((patch, background, opacity)) = self.patch {
            painter.rect_filled(patch, self.size * 0.15, colour(background).gamma_multiply(opacity));
        }
        let font = FontId::new(self.size, fonts::furigana());
        for &(kana, at) in &self.kana {
            outlined(painter, at, kana, font.clone(), colour(self.text), self.outline.map(colour));
        }
    }
}

/// Places all furigana of a frame that is shown in `area`.
pub fn place_all(area: Rect, frame: &Frame, known: &Known, settings: &Settings) -> Vec<Placed> {
    let mut placed = Vec::new();
    let (w, h) = frame.image;
    let to_points = vec2(area.width() / w.max(1) as f32, area.height() / h.max(1) as f32);
    let cover = frame.cover.map(|c| {
        // Another window's position, in the same units as this drawing.
        let unit = vec2(area.width() / frame.bounds.w.max(1) as f32, area.height() / frame.bounds.h.max(1) as f32);
        let min = vec2((c.x - frame.bounds.x) as f32, (c.y - frame.bounds.y) as f32);
        Rect::from_min_size(area.min + min * unit, vec2(c.w as f32, c.h as f32) * unit)
    });
    for mark in &frame.marks {
        if known.covers(&mark.lemma, &mark.reading) {
            continue;
        }
        let k = mark.kanji;
        let kanji = Rect::from_min_size(area.min + vec2(k.x, k.y) * to_points, vec2(k.w, k.h) * to_points);
        if cover.is_some_and(|c| c.intersects(kanji)) {
            continue;
        }
        // Long furigana may reach over kana next to the word, but not over other furigana.
        let crowded = frame.marks.iter().any(|other| {
            let o = other.kanji;
            let (gap, aside) = if mark.vertical {
                ((o.y - k.bottom()).max(k.y - o.bottom()), (o.x - k.x).abs() / k.w)
            } else {
                ((o.x - k.right()).max(k.x - o.right()), (o.y - k.y).abs() / k.h)
            };
            let height = if mark.vertical { k.w } else { k.h };
            (-0.5 * height..0.3 * height).contains(&gap) && aside < 0.5
        });
        let spare = if crowded { 0.15 } else { 0.6 };
        placed.push(place(mark, kanji, mark.room * to_points.y, spare, settings, area));
    }
    placed
}

/// Least time the dot takes to go from red to green, so that it can be seen
/// for a small file too; how long it then stays; and how long it fades.
const FILL: f32 = 1.4;
const STAY: f32 = 0.9;
const FADE: f32 = 0.5;

/// Colour and strength of the progress dot after `elapsed` seconds, `ended`
/// seconds after the end if that was reached. `None` once it is gone.
fn progress_dot(stage: &Stage, elapsed: f32, ended: Option<f32>) -> Option<(Color32, f32)> {
    const RED: Color32 = Color32::from_rgb(226, 74, 62);
    const YELLOW: Color32 = Color32::from_rgb(240, 190, 50);
    const GREEN: Color32 = Color32::from_rgb(72, 190, 92);
    let fade = |since: f32| 1.0 - (since / FADE).clamp(0.0, 1.0);
    let share = match stage {
        Stage::Off | Stage::NoFilm => return None,
        Stage::Reading(share) => share.min(0.99),
        Stage::Ready { .. } => 1.0,
        // Goes out without ever turning green.
        Stage::NoSubtitles(_) | Stage::Failed(_) => {
            let strength = fade(ended? - STAY);
            return (strength > 0.0).then_some((RED, strength));
        }
    };
    let shown = share.min(elapsed / FILL);
    let colour = if shown >= 1.0 {
        GREEN
    } else if shown >= 0.4 {
        YELLOW
    } else {
        RED
    };
    let done = ended.map_or(0.0, |ended| ended.min(elapsed - FILL));
    let strength = if shown >= 1.0 { fade(done - STAY) } else { 1.0 };
    (strength > 0.0).then_some((colour, strength))
}

/// Shows how far reading ahead has come. Returns whether it is still visible.
fn draw_progress(painter: &Painter, area: Rect, ahead: &ReadAhead) -> bool {
    let ended = ahead.ended.map(|at| at.elapsed().as_secs_f32());
    let Some((colour, strength)) = progress_dot(&ahead.stage, ahead.started.elapsed().as_secs_f32(), ended) else {
        return false;
    };
    let at = area.max - vec2(16.0, 16.0);
    painter.circle_filled(at, 6.5, Color32::BLACK.gamma_multiply(0.45 * strength));
    painter.circle_filled(at, 4.5, colour.gamma_multiply(0.9 * strength));
    true
}

/// Draws a line of text with its furigana, to show what the settings do.
/// `words` are the text and, for each piece, the kana above it.
pub fn sample(painter: &Painter, centre: Pos2, height: f32, words: &[(&str, &str)], style: Style, settings: &Settings) {
    let count: usize = words.iter().map(|(text, _)| text.chars().count()).sum();
    let mut left = centre.x - height * count as f32 / 2.0;
    for (text, kana) in words {
        let piece = Rect::from_min_size(pos2(left, centre.y - height / 2.0), vec2(height * text.chars().count() as f32, height));
        for (i, c) in text.chars().enumerate() {
            let at = pos2(left + height * (i as f32 + 0.5), centre.y);
            outlined(painter, at, c, FontId::proportional(height), colour(style.text), style.outline.map(colour));
        }
        if !kana.is_empty() {
            let kanji = crate::ocr::Rect { x: piece.left(), y: piece.top(), w: piece.width(), h: piece.height() };
            place(&Mark::sample(kanji, kana, style), piece, height, 0.6, settings, painter.clip_rect()).draw(painter);
        }
        left = piece.right();
    }
}

fn outlined(painter: &Painter, at: Pos2, c: char, font: FontId, colour: Color32, outline: Option<Color32>) {
    if let Some(outline) = outline {
        let reach = (font.size * 0.09).clamp(1.0, 2.5);
        for (dx, dy) in [(-1., -1.), (0., -1.), (1., -1.), (-1., 0.), (1., 0.), (-1., 1.), (0., 1.), (1., 1.)] {
            painter.text(at + vec2(dx, dy) * reach, Align2::CENTER_CENTER, c, font.clone(), outline);
        }
    }
    painter.text(at, Align2::CENTER_CENTER, c, font, colour);
}

/// `room` is the free space beside the kanji, and `spare` how far furigana may
/// reach past both ends of it together, as a share of the text height.
fn place(mark: &Mark, kanji: Rect, room: f32, spare: f32, settings: &Settings, screen: Rect) -> Placed {
    let count = mark.kana.chars().count().max(1) as f32;
    let (length, height) =
        if mark.vertical { (kanji.height(), kanji.width()) } else { (kanji.width(), kanji.height()) };
    // Shrink when the lines are close together or the reading is long, but
    // never below a readable size.
    let wanted = height * settings.size;
    let smallest = (height * 0.3).max(7.5).min(wanted.max(5.0));
    // Someone who asks for large furigana accepts that they may touch.
    let larger = (settings.size / Settings::default().size).max(1.0);
    let size = wanted
        .min(room.max(height * 0.33 * larger))
        .min((length + height * spare) / count * larger.sqrt())
        .max(smallest);

    // Each kana is placed on its own so that short readings spread out over
    // the kanji and vertical text can run downwards.
    let advance = if count * size < length { (length / count).min(size * 1.25) } else { size };
    let total = advance * count;
    let centre = if mark.vertical { kanji.center().y } else { kanji.center().x };
    let mut start = centre - total / 2.0;
    let (low, high) = if mark.vertical { (screen.top(), screen.bottom()) } else { (screen.left(), screen.right()) };
    start = start.min(high - total).max(low);

    // In the middle of a gap that is too narrow, they touch neither side much.
    let away = if room < size { room / 2.0 } else { size * if mark.other_side { 0.62 } else { 0.58 } };
    let across = match (mark.vertical, mark.other_side) {
        (false, false) => (kanji.top() - away).max(screen.top() + size * 0.5),
        (false, true) => (kanji.bottom() + away).min(screen.bottom() - size * 0.5),
        (true, false) => (kanji.right() + away).min(screen.right() - size * 0.5),
        (true, true) => (kanji.left() - away).max(screen.left() + size * 0.5),
    };
    let at = |i: f32| -> Pos2 {
        let along = start + advance * (i + 0.5);
        if mark.vertical { pos2(across, along) } else { pos2(along, across) }
    };

    let style = mark.style;
    let text = settings.text_colour.unwrap_or(style.text);
    // A chosen background goes behind all furigana. The page's own colour only
    // blends in where it is plain; over a picture, an outline is used instead.
    let outlined_text = style.outline.is_some() || !style.plain;
    let background = settings.background.or((!outlined_text).then_some(style.background));
    let opacity = if background.is_some() { settings.opacity } else { 0.0 };
    let outline = (outlined_text && opacity < 0.6).then(|| {
        let contrast = if luminance(text) > 128.0 { [0; 3] } else { [255; 3] };
        style.outline.filter(|_| settings.text_colour.is_none()).unwrap_or(contrast)
    });
    let patch = background.filter(|_| opacity > 0.0).map(|background| {
        let extent = if mark.vertical { vec2(size, total) } else { vec2(total, size) };
        (Rect::from_center_size(at(count / 2.0 - 0.5), extent + Vec2::splat(1.0)), background, opacity)
    });
    let kana = mark.kana.chars().enumerate().map(|(i, kana)| (kana, at(i as f32))).collect();
    Placed { size, kana, text, outline, patch }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_dot_turns_green_and_goes_away() {
        let ready = Stage::Ready { name: String::new(), lines: 1 };
        let dot = |stage: &Stage, elapsed, ended| progress_dot(stage, elapsed, ended).map(|(c, _)| c);
        // Even for a file that is read at once, every colour is seen.
        let (red, yellow, green) = (dot(&ready, 0.1, Some(0.1)), dot(&ready, 0.8, Some(0.8)), dot(&ready, 1.5, Some(1.5)));
        assert!(red.is_some() && yellow.is_some() && green.is_some());
        assert!(red != yellow && yellow != green);
        assert_eq!(dot(&ready, 4.0, Some(4.0)), None);
        // It never looks finished before it is.
        assert_eq!(dot(&Stage::Reading(1.0), 60.0, None), yellow);
        assert_eq!(dot(&Stage::NoFilm, 0.0, None), None);
        assert_eq!(dot(&Stage::NoSubtitles(String::new()), 0.2, Some(0.1)), red);
        assert_eq!(dot(&Stage::NoSubtitles(String::new()), 3.0, Some(2.9)), None);
    }
}

//! The Live tab: the text on screen with furigana, as on the phone. A word can
//! be clicked for its meaning. Pictures can be read here too.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::thread;

use anyhow::{Context, Result};
use eframe::egui::{
    self, Align, Align2, Button, Color32, CursorIcon, FontId, Layout, Panel, Pos2, Rect, RichText, ScrollArea, Sense,
    TextureHandle, Ui, pos2, vec2,
};

use crate::app::{palette, ruby_word};
use crate::engine::{Engine, Passage, Photo};
use crate::fonts;
use crate::lists::Lists;
use crate::overlay;
use crate::store::{Entry, Known};

/// Height of the text, and of a line of it with furigana.
const TEXT: f32 = 25.0;
const LINE: f32 = 50.0;

struct Shown {
    photo: Photo,
    texture: TextureHandle,
}

#[derive(Default)]
pub struct Live {
    /// The last text, which stays readable between two subtitles.
    last: Arc<Vec<Passage>>,
    /// The word that was clicked.
    chosen: Option<Entry>,
    reading: Option<Receiver<Result<Photo>>>,
    photo: Option<Shown>,
    problem: Option<String>,
}

pub fn is_picture(file: &Path) -> bool {
    file.extension().is_some_and(|e| ["png", "jpg", "jpeg"].iter().any(|known| e.eq_ignore_ascii_case(known)))
}

/// Something on a line that is not split when the line is full.
struct Piece {
    text: String,
    kana: String,
    /// The word it belongs to.
    word: Option<usize>,
}

/// Splits a passage into characters, groups of kanji with kana above them, and
/// words in other scripts.
fn pieces(passage: &Passage) -> Vec<Piece> {
    let text: Vec<char> = passage.text.chars().collect();
    let mut pieces: Vec<Piece> = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let word = passage.words.iter().position(|w| w.range.contains(&at));
        let ruby = word.and_then(|w| passage.words[w].ruby.iter().find(|r| r.range.start == at && !r.range.is_empty()));
        if let Some(ruby) = ruby {
            let end = ruby.range.end.min(text.len());
            pieces.push(Piece { text: text[at..end].iter().collect(), kana: ruby.kana.clone(), word });
            at = end;
            continue;
        }
        let latin = |c: char| c.is_alphanumeric() && (c as u32) < 0x2000;
        match pieces.last_mut() {
            Some(last) if latin(text[at]) && word.is_none() && last.word.is_none() && last.text.ends_with(latin) => {
                last.text.push(text[at]);
            }
            _ => pieces.push(Piece { text: text[at].into(), kana: String::new(), word }),
        }
        at += 1;
    }
    pieces
}

/// Menus and other text without any Japanese is left out.
fn is_japanese(passage: &Passage) -> bool {
    passage.text.chars().any(|c| ('ぁ'..='ヿ').contains(&c) || crate::text::is_kanji(c))
}

/// Shows a passage and returns the word that was clicked.
fn passage(ui: &mut Ui, id: usize, passage: &Passage, known: &Known, old: bool) -> Option<Entry> {
    let colours = palette(ui);
    let fade = |colour: Color32| if old { colour.gamma_multiply(0.5) } else { colour };
    let (ink, accent) = (fade(ui.visuals().text_color()), fade(colours.accent));
    let font = FontId::proportional(TEXT);
    let pieces = pieces(passage);
    let width = ui.available_width();
    let mut spots: Vec<(Pos2, f32)> = Vec::new();
    let (mut x, mut y) = (0.0, 0.0);
    for piece in &pieces {
        let wide = ui.painter().layout_no_wrap(piece.text.clone(), font.clone(), ink).size().x;
        // Punctuation doesn't begin a line.
        let hangs = piece.text.starts_with(['、', '。', '」', '』', '）', '！', '？', 'ー']);
        if x > 0.0 && x + wide > width - if hangs { 0.0 } else { TEXT } {
            (x, y) = (0.0, y + LINE);
        }
        spots.push((pos2(x, y), wide));
        x += wide;
    }
    let (area, _) = ui.allocate_exact_size(vec2(width, y + LINE), Sense::hover());
    let mut clicked = None;
    let known_words: Vec<bool> = passage.words.iter().map(|w| known.covers(&w.lemma, &w.reading)).collect();
    let rects: Vec<Rect> = spots
        .iter()
        .map(|(at, wide)| Rect::from_min_size(area.min + at.to_vec2(), vec2(*wide, LINE)))
        .collect();
    let mut hovered = None;
    for (i, (piece, rect)) in pieces.iter().zip(&rects).enumerate() {
        let Some(word) = piece.word else { continue };
        let response = ui.interact(*rect, ui.scope_id().with((id, i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        if response.hovered() {
            hovered = Some(word);
        }
        if response.clicked() {
            let word = &passage.words[word];
            clicked = Some(Entry { lemma: word.lemma.clone(), reading: word.reading.clone(), ..Entry::default() });
        }
    }
    let painter = ui.painter();
    for (piece, rect) in pieces.iter().zip(&rects) {
        if piece.word.is_some() && piece.word == hovered {
            painter.rect_filled(rect.with_min_y(rect.top() + 4.0), 4.0, ui.visuals().widgets.inactive.bg_fill);
        }
    }
    for (piece, rect) in pieces.iter().zip(&rects) {
        painter.text(pos2(rect.left(), rect.top() + 33.0), Align2::LEFT_CENTER, &piece.text, font.clone(), ink);
        if !piece.kana.is_empty() && piece.word.is_some_and(|w| !known_words[w]) {
            let count = piece.kana.chars().count() as f32;
            let size = 12.0_f32.min((rect.width() + TEXT * 0.5) / count).max(7.0);
            let at = pos2(rect.center().x, rect.top() + 12.0);
            painter.text(at, Align2::CENTER_CENTER, &piece.kana, FontId::new(size, fonts::furigana()), accent);
        }
    }
    clicked
}

impl Live {
    /// Forgets the text of another window.
    pub fn restart(&mut self) {
        self.last = Arc::default();
        self.chosen = None;
        self.photo = None;
    }

    /// Reads a picture file in the background.
    pub fn open(&mut self, file: PathBuf, engine: &Engine) {
        let (sender, result) = channel();
        let engine = engine.clone();
        thread::spawn(move || {
            let read = || {
                let bytes = std::fs::read(&file).with_context(|| format!("could not open {}", file.display()))?;
                engine.read_photo(&bytes)
            };
            let _ = sender.send(read());
            engine.refresh();
        });
        self.reading = Some(result);
        self.problem = None;
    }

    /// Shows the tab. Returns the problem if something could not be saved.
    pub fn show(&mut self, ui: &mut Ui, engine: &Engine, lists: &mut Lists) -> Result<()> {
        if let Some(result) = self.reading.as_ref().and_then(|r| r.try_recv().ok()) {
            self.reading = None;
            match result {
                Ok(photo) => {
                    let size = [photo.image.width() as usize, photo.image.height() as usize];
                    let image = egui::ColorImage::from_rgb(size, photo.image.as_raw());
                    let texture = ui.ctx().load_texture("photo", image, egui::TextureOptions::LINEAR);
                    self.photo = Some(Shown { photo, texture });
                }
                Err(problem) => self.problem = Some(format!("The picture can't be read: {problem:#}")),
            }
        }
        let saved = self.details(ui, engine, lists);
        let (passages, known, settings, watching, enabled) = {
            let state = engine.state();
            (state.passages.clone(), state.known.clone(), state.settings.clone(), state.target.is_some(), state.enabled)
        };
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.set_height(30.0);
            if self.photo.is_some() && ui.button("Back to the window").clicked() {
                self.photo = None;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                #[cfg(any(windows, target_os = "macos"))]
                if ui.add_enabled(self.reading.is_none(), Button::new("Read a picture…")).clicked()
                    && let Some(file) = rfd::FileDialog::new().add_filter("Pictures", &["png", "jpg", "jpeg"]).pick_file()
                {
                    self.open(file, engine);
                }
                let hint = match (&self.reading, &self.problem) {
                    (Some(_), _) => "Reading the picture…",
                    (None, Some(problem)) => problem.as_str(),
                    (None, None) => "Click a word for its meaning. Pictures can be dropped here.",
                };
                ui.add(egui::Label::new(RichText::new(hint).color(palette(ui).muted).size(13.0)).truncate());
            });
        });
        ui.add_space(4.0);
        ScrollArea::vertical().id_salt(self.photo.is_some()).auto_shrink(false).show(ui, |ui| {
            let mut shown = passages.clone();
            let mut old = false;
            if let Some(Shown { photo, texture }) = &self.photo {
                let share = (ui.available_width() / photo.image.width() as f32).min(1.0);
                let size = vec2(photo.image.width() as f32, photo.image.height() as f32) * share;
                let (area, _) = ui.allocate_exact_size(size, Sense::hover());
                let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                let painter = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
                painter.image(texture.id(), area, whole, Color32::WHITE);
                overlay::draw(&painter, area, &photo.frame, &known, &settings);
                ui.add_space(12.0);
                shown = photo.passages.clone();
            } else if passages.iter().any(is_japanese) {
                self.last = passages;
            } else if watching && enabled {
                (shown, old) = (self.last.clone(), true);
            }
            let mut empty = true;
            for (i, text) in shown.iter().filter(|p| is_japanese(p)).enumerate() {
                empty = false;
                if let Some(word) = passage(ui, i, text, &known, old) {
                    self.chosen = Some(word);
                }
                ui.add_space(10.0);
            }
            if empty {
                let text = match (&self.photo, watching, enabled) {
                    (Some(_), ..) => "No Japanese text was found in this picture.",
                    (_, false, _) => "Text from the window you choose appears here, with furigana.",
                    (_, _, false) => "Furigana is switched off.",
                    _ => "No Japanese text is on screen.",
                };
                ui.add_space(48.0);
                ui.vertical_centered(|ui| ui.label(RichText::new(text).color(palette(ui).muted)));
            }
        });
        saved
    }

    /// The meaning of the word that was clicked.
    fn details(&mut self, ui: &mut Ui, engine: &Engine, lists: &mut Lists) -> Result<()> {
        let Some(word) = self.chosen.clone() else { return Ok(()) };
        let (known, by_kanji, settings) = {
            let state = engine.state();
            let known = state.known.covers(&word.lemma, &word.reading);
            (known, known && !state.known.words.contains(&word.key()), state.settings.clone())
        };
        let mut saved = Ok(());
        Panel::bottom("word").show(ui, |ui| {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let width = ui.available_width();
                ruby_word(ui, &word.lemma, &word.reading, width * 0.55);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        self.chosen = None;
                    }
                    let button = ui
                        .add_enabled(!by_kanji, Button::new("Known").selected(known))
                        .on_disabled_hover_text("Every kanji in this word is marked as known");
                    if button.clicked() {
                        saved = engine.change_known(|all| {
                            if known { all.words.remove(&word.key()) } else { all.words.insert(word.key()) };
                        });
                    }
                });
            });
            for line in lists.word_lines(&word, &settings) {
                ui.label(line);
            }
            ui.add_space(4.0);
        });
        saved
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::{Ruby, WordInText};

    #[test]
    fn splits_a_passage_for_wrapping() {
        let word = WordInText {
            range: 6..9,
            lemma: "食べる".into(),
            reading: "たべる".into(),
            ruby: vec![Ruby { range: 6..7, kana: "た".into() }],
        };
        let passage = Passage { text: "Anna、も食べた。".into(), words: vec![word] };
        let pieces = pieces(&passage);
        let text: Vec<(&str, &str)> = pieces.iter().map(|p| (p.text.as_str(), p.kana.as_str())).collect();
        assert_eq!(text, [("Anna", ""), ("、", ""), ("も", ""), ("食", "た"), ("べ", ""), ("た", ""), ("。", "")]);
        assert_eq!(pieces.iter().filter(|p| p.word == Some(0)).count(), 3);
        assert!(is_japanese(&passage) && !is_japanese(&Passage { text: "File".into(), words: Vec::new() }));
    }
}

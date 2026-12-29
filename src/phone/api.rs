//! What the phone can ask for once it is connected. It can't choose a window
//! or learn which windows are open: that is left to the desktop.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use eframe::egui::{Rect, pos2};
use serde_json::{Value, json};

use super::{Shared, lock};
use crate::engine::{Frame, Passage, shrink};
use crate::lists::{Show, WordRow};
use crate::overlay;
use crate::store::{Entry, Known, Settings};
use crate::text::{align, is_kanji};

/// How long a question for news waits for some.
const NEWS: Duration = Duration::from_secs(20);
/// Longest side of the picture that is sent to the phone.
const PICTURE: u32 = 1400;
const MOST_ROWS: usize = 500;

fn text(body: &Value, name: &str) -> Result<String> {
    Ok(body[name].as_str().with_context(|| format!("{name} is missing"))?.to_string())
}

impl Shared {
    pub(super) fn call(&self, call: &str, body: &Value, token: &str) -> Result<Value> {
        let engine = &self.engine;
        match call {
            "news" => Ok(self.news(body["since"].as_str().unwrap_or_default(), token)),
            "words" | "kanji" => self.list(call, body),
            "word" => {
                let entry = Entry { lemma: text(body, "lemma")?, reading: text(body, "reading")?, ..Entry::default() };
                let (known, settings) = {
                    let state = engine.state();
                    (state.known.clone(), state.settings.clone())
                };
                let row = WordRow {
                    known: known.covers(&entry.lemma, &entry.reading),
                    by_kanji: !known.words.contains(&entry.key()),
                    logged: false,
                    entry,
                };
                Ok(self.word(&row, &settings))
            }
            "known" => {
                let now_known = body["known"].as_bool().context("known is missing")?;
                if let Some(kanji) = body["kanji"].as_str() {
                    let kanji = kanji.chars().next().filter(|c| is_kanji(*c)).context("that is not a kanji")?;
                    engine.change_known(|known| {
                        if now_known { known.kanji.insert(kanji) } else { known.kanji.remove(&kanji) };
                    })?;
                } else {
                    let key = Entry { lemma: text(body, "lemma")?, reading: text(body, "reading")?, ..Entry::default() }.key();
                    engine.change_known(|known| {
                        if now_known { known.words.insert(key) } else { known.words.remove(&key) };
                    })?;
                }
                Ok(json!({}))
            }
            "remove" => {
                let entry = Entry { lemma: text(body, "lemma")?, reading: text(body, "reading")?, ..Entry::default() };
                engine.remove_word(&entry.key())?;
                Ok(json!({}))
            }
            "clear" => {
                engine.clear_log()?;
                Ok(json!({}))
            }
            "show" => {
                let on = body["on"].as_bool().context("on is missing")?;
                if engine.state().enabled != on {
                    engine.toggle();
                }
                Ok(json!({}))
            }
            "settings" => {
                let settings = engine.state().settings.clone();
                engine.change_settings(changed(&settings, body)?)?;
                Ok(json!({}))
            }
            "export" => {
                let (path, cards) = engine.export(&mut lock(&self.lists).dictionary)?;
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                Ok(json!({ "cards": cards, "name": name, "link": self.offer(path) }))
            }
            "picture" => self.picture(),
            "leave" => {
                lock(&self.config).devices.retain(|d| d.token != token);
                self.save()?;
                engine.refresh();
                Ok(json!({}))
            }
            _ => bail!("this version of the app does not know \"{call}\""),
        }
    }

    /// Waits until something differs from what the phone has.
    fn news(&self, since: &str, token: &str) -> Value {
        let asked = Instant::now();
        loop {
            let mut state = self.state();
            let mut hash = DefaultHasher::new();
            state.to_string().hash(&mut hash);
            let version = format!("{:016x}", hash.finish());
            let gone = !lock(&self.config).devices.iter().any(|d| d.token == token);
            if version != since || gone || asked.elapsed() > NEWS || self.stopped.load(Ordering::Relaxed) {
                state["version"] = version.into();
                return state;
            }
            thread::sleep(Duration::from_millis(60));
        }
    }

    fn state(&self) -> Value {
        let picture = lock(&self.config).picture;
        let state = self.engine.state();
        let (summary, _) = state.summary();
        // Changes whenever the lists have to be fetched again.
        let mut log = DefaultHasher::new();
        let latest = state.session.entries.last();
        (state.session.entries.len(), latest.map(|e| (&e.lemma, &e.reading))).hash(&mut log);
        (&state.known.words, &state.known.kanji).hash(&mut log);
        let mut settings = serde_json::to_value(&state.settings).unwrap_or_default();
        if let Some(settings) = settings.as_object_mut() {
            // Belongs to the keyboard of the desktop.
            settings.remove("toggle_key");
        }
        json!({
            "summary": summary,
            "window": state.target.as_ref().map(|t| &t.title),
            "enabled": state.enabled,
            "learning": state.learning().len(),
            "log": format!("{:016x}", log.finish()),
            "passages": state.passages.iter().map(|p| passage(p, &state.known)).collect::<Vec<_>>(),
            "settings": settings,
            "picture": picture,
            "app": crate::VERSION,
        })
    }

    fn list(&self, which: &str, body: &Value) -> Result<Value> {
        let show = match body["show"].as_str() {
            Some("known") => Show::Known,
            Some("all") => Show::All,
            _ => Show::Learning,
        };
        let search = body["search"].as_str().unwrap_or_default();
        let most = body["most"].as_u64().map_or(100, |n| (n as usize).min(MOST_ROWS));
        let (session, known, settings) = {
            let state = self.engine.state();
            (state.session.clone(), state.known.clone(), state.settings.clone())
        };
        let mut lists = lock(&self.lists);
        if which == "kanji" {
            let rows = lists.kanji(&session, &known, show, search);
            let total = rows.len();
            let rows: Vec<Value> = rows
                .iter()
                .take(most)
                .map(|r| json!({ "kanji": r.kanji, "known": r.known, "lines": lists.kanji_lines(r, &settings) }))
                .collect();
            return Ok(json!({ "total": total, "rows": rows }));
        }
        let rows = lists.words(&session, &known, show, search);
        drop(lists);
        let total = rows.len();
        let rows: Vec<Value> = rows.iter().take(most).map(|r| self.word(r, &settings)).collect();
        Ok(json!({ "total": total, "rows": rows }))
    }

    fn word(&self, row: &WordRow, settings: &Settings) -> Value {
        let entry = &row.entry;
        json!({
            "lemma": entry.lemma,
            "reading": entry.reading,
            "ruby": ruby(&entry.lemma, align(&entry.lemma, &entry.reading).iter().map(|r| (r.range.clone(), &r.kana))),
            "lines": lock(&self.lists).word_lines(entry, settings),
            "sentence": entry.sentence,
            "known": row.known,
            "byKanji": row.known && row.by_kanji,
            "logged": row.logged,
        })
    }

    fn picture(&self) -> Result<Value> {
        if !lock(&self.config).picture {
            bail!("The desktop app does not share the picture.");
        }
        let Some((image, frame)) = self.engine.picture() else { return Ok(json!({ "image": null })) };
        let (known, settings) = {
            let state = self.engine.state();
            (state.known.clone(), state.settings.clone())
        };
        let small = shrink(&image, PICTURE);
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 72).encode_image(&small)?;
        let mut result = marks(&frame, &known, &settings);
        result["image"] = format!("data:image/jpeg;base64,{}", base64(&jpeg)).into();
        Ok(result)
    }

    /// Reads the text in a photo or a screenshot from the phone.
    pub(super) fn photo(&self, body: &[u8]) -> Result<Value> {
        let _turn = lock(&self.photo);
        let photo = self.engine.read_photo(body)?;
        let state = self.engine.state();
        let mut result = marks(&photo.frame, &state.known, &state.settings);
        result["passages"] = photo.passages.iter().map(|p| passage(p, &state.known)).collect();
        Ok(result)
    }
}

/// The settings with what the phone changed. Unknown names are ignored, and so
/// is the shortcut key, which only the desktop can check.
fn changed(settings: &Settings, changes: &Value) -> Result<Settings> {
    let mut all = serde_json::to_value(settings)?;
    let changes = changes.as_object().context("there are no settings in that")?;
    for (name, value) in changes.iter().filter(|(name, _)| *name != "toggle_key") {
        if let Some(old) = all.get_mut(name) {
            *old = value.clone();
        }
    }
    Ok(Settings::checked(serde_json::from_value(all).context("that setting is not possible")?))
}

/// Splits a text into pieces with and without kana above them.
fn ruby<'a>(text: &str, ruby: impl Iterator<Item = (std::ops::Range<usize>, &'a String)>) -> Vec<(String, String)> {
    let text: Vec<char> = text.chars().collect();
    let mut pieces = Vec::new();
    let mut from = 0;
    let part = |from: usize, to: usize| text[from..to].iter().collect::<String>();
    for (range, kana) in ruby {
        if range.start > from {
            pieces.push((part(from, range.start), String::new()));
        }
        pieces.push((part(range.start, range.end), kana.clone()));
        from = range.end;
    }
    if from < text.len() {
        pieces.push((part(from, text.len()), String::new()));
    }
    pieces
}

/// A passage as a row of words, and of the text between them.
fn passage(passage: &Passage, known: &Known) -> Value {
    let text: Vec<char> = passage.text.chars().collect();
    let part = |from: usize, to: usize| text[from..to].iter().collect::<String>();
    let mut pieces = Vec::new();
    let mut from = 0;
    for word in &passage.words {
        let (start, end) = (word.range.start, word.range.end);
        if start > from {
            pieces.push(json!({ "text": part(from, start) }));
        }
        let kana = word.ruby.iter().map(|r| (r.range.start - start..r.range.end - start, &r.kana));
        pieces.push(json!({
            "ruby": ruby(&part(start, end), kana),
            "lemma": word.lemma,
            "reading": word.reading,
            "known": known.covers(&word.lemma, &word.reading),
        }));
        from = end;
    }
    if from < text.len() {
        pieces.push(json!({ "text": part(from, text.len()) }));
    }
    Value::Array(pieces)
}

/// Furigana as the overlay would draw them, in pixels of the picture.
fn marks(frame: &Frame, known: &Known, settings: &Settings) -> Value {
    let (width, height) = frame.image;
    let area = Rect::from_min_max(pos2(0.0, 0.0), pos2(width as f32, height as f32));
    let marks: Vec<Value> = overlay::place_all(area, frame, known, settings)
        .into_iter()
        .map(|m| {
            json!({
                "size": m.size,
                "kana": m.kana.iter().map(|(c, at)| json!([c, at.x, at.y])).collect::<Vec<_>>(),
                "text": m.text,
                "outline": m.outline,
                "patch": m.patch.map(|(r, colour, opacity)| json!({
                    "x": r.min.x, "y": r.min.y, "w": r.width(), "h": r.height(), "colour": colour, "opacity": opacity,
                })),
            })
        })
        .collect();
    json!({ "width": width, "height": height, "marks": marks })
}

fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let bits = group.iter().fold(0u32, |bits, &b| bits << 8 | u32::from(b)) << (8 * (3 - group.len()));
        for i in 0..4 {
            let letter = LETTERS[(bits >> (18 - 6 * i)) as usize & 63];
            text.push(if i <= group.len() { char::from(letter) } else { '=' });
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_base64() {
        for (plain, encoded) in [("", ""), ("M", "TQ=="), ("Ma", "TWE="), ("Man", "TWFu"), ("Many", "TWFueQ==")] {
            assert_eq!(base64(plain.as_bytes()), encoded);
        }
    }

    #[test]
    fn a_phone_changes_only_settings_that_exist() {
        let old = Settings { toggle_key: Some("F8".into()), ..Settings::default() };
        let new = changed(&old, &json!({ "korean": false, "size": 9.0, "toggle_key": "F9", "other": 1 })).unwrap();
        assert!(!new.languages.korean && new.languages.english);
        assert_eq!((new.size, new.toggle_key.as_deref()), (1.0, Some("F8")));
        assert!(changed(&old, &json!({ "size": "big" })).is_err());
    }

    #[test]
    fn splits_words_into_pieces() {
        let kana = "た".to_string();
        assert_eq!(
            ruby("食べる", [(0..1, &kana)].into_iter()),
            [("食".into(), "た".into()), ("べる".to_string(), String::new())]
        );
    }
}

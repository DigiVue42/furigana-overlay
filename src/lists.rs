//! The word and kanji lists, as shown on the desktop and on the phone.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::dict::{Dictionary, Kanji, Word};
use crate::store::{Entry, Known, Session, Settings};
use crate::text::is_kanji;

#[derive(Clone, Copy, PartialEq)]
pub enum Show {
    Learning,
    Known,
    All,
}

pub struct WordRow {
    pub entry: Entry,
    pub known: bool,
    /// Known only because every kanji in it is.
    pub by_kanji: bool,
    /// In the log of this session, rather than only among the known words.
    pub logged: bool,
}

pub struct KanjiRow {
    pub kanji: char,
    pub known: bool,
    /// The words of this session that it is in.
    pub words: Vec<String>,
}

/// Looks up meanings once and remembers them.
#[derive(Default)]
pub struct Lists {
    pub dictionary: Dictionary,
    words: HashMap<String, Word>,
    kanji: HashMap<char, Kanji>,
}

fn matches(show: Show, known: bool, search: &str, text: &[&str]) -> bool {
    let shown = match show {
        Show::Learning => !known,
        Show::Known => known,
        Show::All => true,
    };
    shown && (search.is_empty() || text.iter().any(|t| t.to_lowercase().contains(search)))
}

impl Lists {
    fn word(&mut self, entry: &Entry) -> &Word {
        let dictionary = &mut self.dictionary;
        self.words
            .entry(entry.key())
            .or_insert_with(|| dictionary.word(&entry.lemma, &entry.reading).unwrap_or_default())
    }

    fn one_kanji(&mut self, kanji: char) -> &Kanji {
        let dictionary = &mut self.dictionary;
        self.kanji.entry(kanji).or_insert_with(|| dictionary.kanji(kanji).unwrap_or_default())
    }

    /// Words, the latest first. Known words are listed even if they are not in
    /// this session any more.
    pub fn words(&mut self, session: &Session, known: &Known, show: Show, search: &str) -> Vec<WordRow> {
        let search = search.trim().to_lowercase();
        let logged: HashSet<String> = session.entries.iter().map(Entry::key).collect();
        let only_known = known.words.iter().filter(|key| !logged.contains(*key)).filter_map(|key| {
            let (lemma, reading) = key.split_once('\t')?;
            Some(Entry { lemma: lemma.into(), reading: reading.into(), ..Entry::default() })
        });
        let entries = session.entries.iter().rev().cloned().map(|e| (e, true));
        entries
            .chain(only_known.map(|e| (e, false)))
            .filter_map(|(entry, logged)| {
                let is_known = known.covers(&entry.lemma, &entry.reading);
                let word = self.word(&entry);
                let meanings = [&word.english, &word.korean, &word.vietnamese].map(|m| m.join(" "));
                let text = [&entry.lemma, &entry.reading, &meanings[0], &meanings[1], &meanings[2]];
                matches(show, is_known, &search, &text.map(String::as_str)).then(|| WordRow {
                    known: is_known,
                    by_kanji: is_known && !known.words.contains(&entry.key()),
                    logged,
                    entry,
                })
            })
            .collect()
    }

    /// A word's meanings, one line for each language that is switched on.
    pub fn word_lines(&mut self, entry: &Entry, settings: &Settings) -> Vec<String> {
        let shown = settings.languages;
        let word = self.word(entry);
        if word.english.is_empty() && word.korean.is_empty() && word.vietnamese.is_empty() {
            return vec!["Not in the dictionary".into()];
        }
        [(shown.english, &word.english), (shown.korean, &word.korean), (shown.vietnamese, &word.vietnamese)]
            .into_iter()
            .filter(|(on, meanings)| *on && !meanings.is_empty())
            .map(|(_, meanings)| meanings.join("; "))
            .collect()
    }

    pub fn kanji(&mut self, session: &Session, known: &Known, show: Show, search: &str) -> Vec<KanjiRow> {
        let search = search.trim().to_lowercase();
        let mut words: BTreeMap<char, Vec<String>> = BTreeMap::new();
        let mut order = Vec::new();
        for entry in session.entries.iter().rev() {
            for c in entry.lemma.chars().filter(|c| is_kanji(*c)) {
                let list = words.entry(c).or_insert_with(|| {
                    order.push(c);
                    Vec::new()
                });
                if !list.contains(&entry.lemma) {
                    list.push(entry.lemma.clone());
                }
            }
        }
        // Known kanji are listed even if no word in this log has them.
        order.extend(known.kanji.iter().filter(|c| !words.contains_key(c)));
        order
            .into_iter()
            .filter_map(|kanji| {
                let is_known = known.kanji.contains(&kanji);
                let k = self.one_kanji(kanji);
                let text = [&k.on, &k.kun, &k.english, &k.korean, &k.vietnamese].map(|v| v.join(" "));
                let itself = kanji.to_string();
                let parts: Vec<&str> = text.iter().map(String::as_str).chain([itself.as_str()]).collect();
                matches(show, is_known, &search, &parts).then(|| KanjiRow {
                    kanji,
                    known: is_known,
                    words: words.remove(&kanji).unwrap_or_default(),
                })
            })
            .collect()
    }

    /// Meanings, readings and words of a kanji.
    pub fn kanji_lines(&mut self, row: &KanjiRow, settings: &Settings) -> Vec<String> {
        let shown = settings.languages;
        let k = self.one_kanji(row.kanji);
        let mut readings = k.on.clone();
        readings.extend(k.kun.iter().take(4).cloned());
        let mut meaning = Vec::new();
        if shown.english {
            meaning.push(k.english.iter().take(4).cloned().collect::<Vec<_>>().join(", "));
        }
        if shown.korean {
            meaning.extend(k.korean.first().cloned());
        }
        if shown.vietnamese {
            meaning.push(k.vietnamese.join(", "));
        }
        meaning.retain(|m| !m.is_empty());
        let mut lines = vec![meaning.join("  ·  "), readings.join("、"), row.words.join("、")];
        lines.retain(|line| !line.is_empty());
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Languages, word_key};

    fn session(words: &[(&str, &str)]) -> Session {
        let mut session = Session::new();
        for (lemma, reading) in words {
            session.record(Entry { lemma: (*lemma).into(), reading: (*reading).into(), ..Entry::default() });
        }
        session
    }

    #[test]
    fn lists_words_newest_first_and_known_ones_apart() {
        let session = session(&[("勇者", "ゆうしゃ"), ("世界", "せかい")]);
        let mut known = Known::default();
        known.words.extend([word_key("世界", "せかい"), word_key("平和", "へいわ")]);
        let mut lists = Lists::default();
        let mut names = |show, search: &str| -> Vec<String> {
            lists.words(&session, &known, show, search).into_iter().map(|r| r.entry.lemma).collect()
        };
        assert_eq!(names(Show::All, ""), ["世界", "勇者", "平和"]);
        assert_eq!(names(Show::Learning, ""), ["勇者"]);
        assert_eq!(names(Show::Known, ""), ["世界", "平和"]);
        assert_eq!(names(Show::All, "WORLD"), ["世界"]);
        let kanji = lists.kanji(&session, &known, Show::All, "");
        assert_eq!(kanji.iter().map(|r| r.kanji).collect::<String>(), "世界勇者");
    }

    #[test]
    fn shows_only_the_chosen_languages() {
        let entry = Entry { lemma: "世界".into(), reading: "せかい".into(), ..Entry::default() };
        let mut lists = Lists::default();
        let mut lines = |english, korean, vietnamese| {
            let languages = Languages { english, korean, vietnamese };
            lists.word_lines(&entry, &Settings { languages, ..Settings::default() })
        };
        let all = lines(true, true, true);
        assert_eq!(all.len(), 3);
        assert_eq!(lines(false, true, false), all[1..2]);
        assert!(lines(false, false, false).is_empty());
    }
}

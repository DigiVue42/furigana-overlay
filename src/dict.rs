//! Read-only dictionary data compiled into the app.
//!
//! Each file is a sorted key/value table split into independently compressed
//! blocks (see `xtask`), so memory use stays small: one lookup unpacks one block.

use std::collections::HashMap;
use std::io::Read;

use serde::Deserialize;

pub static LEXICON: &[u8] = include_bytes!("../assets/lexicon.zst");

pub fn unpack(packed: &[u8]) -> Vec<u8> {
    let mut raw = Vec::new();
    ruzstd::decoding::StreamingDecoder::new(packed)
        .expect("embedded data has a valid header")
        .read_to_end(&mut raw)
        .expect("embedded data is intact");
    raw
}

struct Store {
    /// First key of each block, with the packed bytes of the block.
    blocks: Vec<(&'static str, &'static [u8])>,
    cache: HashMap<usize, Vec<u8>>,
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> &'a [u8] {
    let (head, tail) = bytes.split_at(n);
    *bytes = tail;
    head
}

fn take_u16(bytes: &mut &[u8]) -> usize {
    u16::from_le_bytes(take(bytes, 2).try_into().unwrap()) as usize
}

fn take_u32(bytes: &mut &[u8]) -> usize {
    u32::from_le_bytes(take(bytes, 4).try_into().unwrap()) as usize
}

impl Store {
    /// Unpacked blocks to keep. At about 48 KB each this stays under 2 MB per file.
    const CACHED_BLOCKS: usize = 32;

    fn open(mut bytes: &'static [u8]) -> Store {
        assert_eq!(take(&mut bytes, 4), b"FBS1");
        let count = take_u32(&mut bytes);
        let index_len = take_u32(&mut bytes);
        let mut index = take(&mut bytes, index_len);
        let blocks = (0..count)
            .map(|_| {
                let key_len = take_u16(&mut index);
                let key = std::str::from_utf8(take(&mut index, key_len)).unwrap();
                let offset = take_u32(&mut index);
                let len = take_u32(&mut index);
                (key, &bytes[offset..offset + len])
            })
            .collect();
        Store { blocks, cache: HashMap::new() }
    }

    fn get(&mut self, key: &str) -> Option<&str> {
        let block = self.blocks.partition_point(|(first, _)| *first <= key).checked_sub(1)?;
        if self.cache.len() >= Self::CACHED_BLOCKS && !self.cache.contains_key(&block) {
            self.cache.clear();
        }
        let packed = self.blocks[block].1;
        let mut raw = &self.cache.entry(block).or_insert_with(|| unpack(packed))[..];
        while !raw.is_empty() {
            let key_len = take_u16(&mut raw);
            let found = take(&mut raw, key_len);
            let value_len = take_u32(&mut raw);
            let value = take(&mut raw, value_len);
            if found == key.as_bytes() {
                return std::str::from_utf8(value).ok();
            }
        }
        None
    }

    fn parse<T: serde::de::DeserializeOwned>(&mut self, key: &str) -> Option<T> {
        serde_json::from_str(self.get(key)?).ok()
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Word {
    #[serde(rename = "r")]
    pub readings: Vec<String>,
    #[serde(rename = "en")]
    pub english: Vec<String>,
    #[serde(rename = "ko")]
    pub korean: Vec<String>,
    #[serde(rename = "vi")]
    pub vietnamese: Vec<String>,
    /// The Korean meaning was written by AI rather than taken from Wiktionary.
    #[serde(rename = "ka")]
    pub korean_ai: bool,
    #[serde(rename = "va")]
    pub vietnamese_ai: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Kanji {
    pub on: Vec<String>,
    pub kun: Vec<String>,
    #[serde(rename = "en")]
    pub english: Vec<String>,
    /// Sino-Korean readings in hangul.
    #[serde(rename = "ko")]
    pub korean: Vec<String>,
    /// Sino-Vietnamese (Hán Việt) readings.
    #[serde(rename = "vi")]
    pub vietnamese: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Example {
    pub japanese: String,
    pub english: String,
    /// Sentence number on tatoeba.org.
    pub id: String,
}

pub struct Dictionary {
    words: Store,
    spellings: Store,
    examples: Store,
    kanji: Store,
}

impl Default for Dictionary {
    fn default() -> Self {
        Dictionary {
            words: Store::open(include_bytes!("../assets/words.bin")),
            spellings: Store::open(include_bytes!("../assets/spellings.bin")),
            examples: Store::open(include_bytes!("../assets/examples.bin")),
            kanji: Store::open(include_bytes!("../assets/kanji.bin")),
        }
    }
}

impl Dictionary {
    /// Every entry written with this spelling. Only spellings with kanji are indexed.
    pub fn entries(&mut self, spelling: &str) -> Vec<Word> {
        let ids: Vec<String> = self.spellings.parse(spelling).unwrap_or_default();
        ids.iter().filter_map(|id| self.words.parse(id)).collect()
    }

    /// The entry that fits the spelling and hiragana reading best.
    pub fn word(&mut self, spelling: &str, reading: &str) -> Option<Word> {
        let mut entries = self.entries(spelling);
        let best = entries
            .iter()
            .position(|e| e.readings.iter().any(|r| crate::text::to_hiragana(r) == reading))
            .unwrap_or(0);
        (best < entries.len()).then(|| entries.swap_remove(best))
    }

    pub fn kanji(&mut self, kanji: char) -> Option<Kanji> {
        self.kanji.parse(kanji.encode_utf8(&mut [0; 4]))
    }

    pub fn example(&mut self, spelling: &str, reading: &str) -> Option<Example> {
        let all: Vec<(String, String, String, String)> = self.examples.parse(spelling)?;
        // A sentence without a reading note uses the word's usual reading.
        let pick = all
            .iter()
            .find(|e| e.0 == reading)
            .or_else(|| all.iter().find(|e| e.0.is_empty()))?;
        Some(Example { japanese: pick.1.clone(), english: pick.2.clone(), id: pick.3.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_translations_in_all_three_languages() {
        let mut d = Dictionary::default();
        let word = d.word("冒険", "ぼうけん").unwrap();
        assert!(word.english[0].contains("adventure"));
        assert!(word.korean[0].contains("모험"));
        assert!(!word.vietnamese.is_empty());
        assert!(d.word("架空無語", "").is_none());
    }

    #[test]
    fn picks_the_homograph_by_reading() {
        let mut d = Dictionary::default();
        let spicy = d.word("辛い", "からい").unwrap();
        let painful = d.word("辛い", "つらい").unwrap();
        assert_ne!(spicy.english, painful.english);
    }

    #[test]
    fn has_kanji_and_examples() {
        let mut d = Dictionary::default();
        assert_eq!(d.kanji('勇').unwrap().korean, ["용"]);
        assert_eq!(d.kanji('勇').unwrap().vietnamese, ["Dũng"]);
        assert!(d.example("橋", "はし").unwrap().japanese.contains('橋'));
    }
}

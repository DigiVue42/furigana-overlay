//! Splits Japanese text into words and works out the furigana for each kanji.

use std::ops::Range;

use anyhow::Result;
use vibrato::{Dictionary as Lexicon, Tokenizer};

use crate::dict::{self, Dictionary};

pub fn is_kanji(c: char) -> bool {
    matches!(c, '々' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{3134F}')
}

pub fn has_kanji(s: &str) -> bool {
    s.chars().any(is_kanji)
}

fn hiragana(c: char) -> char {
    match c {
        'ァ'..='ヶ' => char::from_u32(c as u32 - 0x60).unwrap_or(c),
        _ => c,
    }
}

pub fn to_hiragana(s: &str) -> String {
    s.chars().map(hiragana).collect()
}

/// Kana to print above some characters of a word.
#[derive(Clone, Debug, PartialEq)]
pub struct Ruby {
    /// Character positions, relative to the start of the text.
    pub range: Range<usize>,
    pub kana: String,
}

#[derive(Clone, Debug)]
pub struct WordInText {
    /// Character positions in the text.
    pub range: Range<usize>,
    /// Dictionary form, such as 食べる for 食べた.
    pub lemma: String,
    /// Reading of the dictionary form, in hiragana.
    pub reading: String,
    pub ruby: Vec<Ruby>,
}

struct Token {
    range: Range<usize>,
    surface: String,
    base: String,
    /// Hiragana, or empty when the lexicon does not know the word.
    reading: String,
    pos: String,
    detail: String,
}

pub struct Analyser {
    tokenizer: Tokenizer,
}

/// Words the lexicon reads in a formal or rarer way than learners meet them.
const PREFERRED: &[(&str, &str)] = &[
    ("明日", "あした"),
    ("日本", "にほん"),
    ("私", "わたし"),
    ("昨日", "きのう"),
    ("一人", "ひとり"),
    ("二人", "ふたり"),
];

fn preferred(word: &str) -> Option<String> {
    PREFERRED.iter().find(|(w, _)| *w == word).map(|(_, kana)| kana.to_string())
}

/// Longest run of tokens that is looked up as one dictionary word.
const MAX_JOIN: usize = 5;

impl Analyser {
    pub fn new() -> Result<Analyser> {
        let lexicon = Lexicon::read(&dict::unpack(dict::LEXICON)[..])?;
        Ok(Analyser { tokenizer: Tokenizer::new(lexicon) })
    }

    fn tokens(&self, text: &str) -> Vec<Token> {
        let mut worker = self.tokenizer.new_worker();
        worker.reset_sentence(text);
        worker.tokenize();
        (0..worker.num_tokens())
            .map(|i| {
                let token = worker.token(i);
                let f: Vec<&str> = token.feature().split(',').collect();
                let field = |i: usize| f.get(i).copied().filter(|v| *v != "*").unwrap_or_default();
                let surface = token.surface().to_string();
                let base = if field(3).is_empty() { surface.clone() } else { field(3).to_string() };
                Token {
                    range: token.range_char(),
                    reading: to_hiragana(field(4)),
                    pos: field(0).to_string(),
                    detail: field(1).to_string(),
                    surface,
                    base,
                }
            })
            .collect()
    }

    /// Finds every word that contains kanji.
    pub fn words(&self, text: &str, dictionary: &mut Dictionary) -> Vec<WordInText> {
        let tokens = self.tokens(text);
        let mut words = Vec::new();
        let mut i = 0;
        while i < tokens.len() {
            let joined = (2..=MAX_JOIN.min(tokens.len() - i))
                .rev()
                .find_map(|n| join(&tokens[i..i + n], dictionary).map(|word| (n, word)));
            let (n, word) = joined.unwrap_or_else(|| (1, single(&tokens[i], dictionary)));
            words.extend(word);
            i += n;
        }
        words
    }
}

fn single(token: &Token, dictionary: &mut Dictionary) -> Option<WordInText> {
    if !has_kanji(&token.surface) {
        return None;
    }
    let mut reading = token.reading.clone();
    let inflected = token.surface != token.base;
    if !inflected {
        if let Some(kana) = preferred(&token.surface) {
            reading = kana;
        } else if token.detail != "固有名詞" && token.detail != "数" && token.detail != "接尾" {
            // Trust the lexicon's choice between readings the dictionary lists,
            // but not a reading the dictionary has never heard of.
            let entries = dictionary.entries(&token.surface);
            if !entries.is_empty() && !entries.iter().any(|e| lists(e, &reading)) {
                reading = first_reading(&entries).unwrap_or(reading);
            }
        }
    }
    build(token.range.clone(), &token.surface, &token.base, &reading, dictionary)
}

/// Treats neighbouring tokens as one word when the dictionary has it: the
/// lexicon splits 勇者 into 勇 + 者, which would teach the wrong words.
fn join(tokens: &[Token], dictionary: &mut Dictionary) -> Option<Option<WordInText>> {
    let last = tokens.last()?;
    let allowed = tokens.iter().enumerate().all(|(i, t)| {
        matches!(t.pos.as_str(), "名詞" | "接頭詞" | "動詞" | "形容詞")
            // Allow set phrases such as 女の子 and 世の中.
            || (t.surface == "の" && i > 0 && i + 1 < tokens.len())
    });
    let starts_a_word = has_kanji(&tokens[0].surface) || matches!(tokens[0].surface.as_str(), "お" | "ご");
    if !allowed || !starts_a_word {
        return None;
    }
    let front: String = tokens[..tokens.len() - 1].iter().map(|t| t.surface.as_str()).collect();
    let lemma = format!("{front}{}", last.base);
    if !has_kanji(&lemma) {
        return None;
    }
    let entries = dictionary.entries(&lemma);
    if entries.is_empty() {
        return None;
    }
    let surface = format!("{front}{}", last.surface);
    let mut reading: String = tokens.iter().map(|t| t.reading.as_str()).collect();
    if let Some(kana) = preferred(&surface) {
        reading = kana;
    } else if surface == lemma && !entries.iter().any(|e| lists(e, &reading)) {
        reading = first_reading(&entries)?;
    }
    let range = tokens[0].range.start..last.range.end;
    Some(build(range, &surface, &lemma, &reading, dictionary))
}

fn lists(entry: &dict::Word, reading: &str) -> bool {
    entry.readings.iter().any(|r| to_hiragana(r) == reading)
}

fn first_reading(entries: &[dict::Word]) -> Option<String> {
    entries.iter().find_map(|e| e.readings.first()).map(|r| to_hiragana(r))
}

fn build(
    range: Range<usize>,
    surface: &str,
    lemma: &str,
    reading: &str,
    dictionary: &mut Dictionary,
) -> Option<WordInText> {
    if reading.is_empty() {
        return None;
    }
    let mut ruby = align(surface, reading);
    let lemma_reading = if surface == lemma {
        reading.to_string()
    } else {
        // Carry the kanji readings over to the dictionary form: 戻し/もどし
        // gives 戻す/もどす. Irregular words such as 来る need the dictionary.
        let carried = carry_over(surface, &ruby, lemma);
        let entries = dictionary.entries(lemma);
        match carried {
            Some(r) if entries.is_empty() || entries.iter().any(|e| lists(e, &r)) => r,
            other => first_reading(&entries).or(other)?,
        }
    };
    for r in &mut ruby {
        r.range = r.range.start + range.start..r.range.end + range.start;
    }
    Some(WordInText { range, lemma: lemma.to_string(), reading: lemma_reading, ruby })
}

fn carry_over(surface: &str, ruby: &[Ruby], lemma: &str) -> Option<String> {
    let surface: Vec<char> = surface.chars().collect();
    let mut out = String::new();
    let mut runs = ruby.iter();
    let lemma: Vec<char> = lemma.chars().collect();
    let mut i = 0;
    while i < lemma.len() {
        if is_kanji(lemma[i]) {
            let run = runs.next()?;
            let kanji = &surface[run.range.clone()];
            if !lemma[i..].starts_with(kanji) {
                return None;
            }
            out.push_str(&run.kana);
            i += kanji.len();
        } else {
            out.push(hiragana(lemma[i]));
            i += 1;
        }
    }
    Some(out)
}

/// Assigns the reading to the kanji in a word, leaving out kana that is already
/// written: 取り戻す/とりもどす gives 取=と and 戻=もど.
pub fn align(surface: &str, reading: &str) -> Vec<Ruby> {
    // 一ヶ月 is read いっかげつ, so ヶ takes part in the kanji around it.
    let needs_reading = |c: char| is_kanji(c) || matches!(c, 'ヶ' | 'ヵ');
    let chars: Vec<char> = surface.chars().collect();
    let kana: Vec<char> = reading.chars().map(hiragana).collect();
    let mut runs: Vec<(Range<usize>, bool)> = Vec::new();
    for (i, &c) in chars.iter().enumerate() {
        match runs.last_mut() {
            Some((range, kanji)) if *kanji == needs_reading(c) => range.end = i + 1,
            _ => runs.push((i..i + 1, needs_reading(c))),
        }
    }

    fn fit(runs: &[(Range<usize>, bool)], chars: &[char], kana: &[char]) -> Option<Vec<Ruby>> {
        let Some(((range, kanji), rest)) = runs.split_first() else {
            return kana.is_empty().then(Vec::new);
        };
        let written = &chars[range.clone()];
        if !kanji {
            let matches = kana.len() >= written.len()
                && written.iter().zip(kana).all(|(&a, &b)| hiragana(a) == b);
            return matches.then(|| fit(rest, chars, &kana[written.len()..])).flatten();
        }
        // Every kanji usually has at least one kana, so try the likely lengths first.
        let lengths = (range.len()..=kana.len()).chain(1..range.len().min(kana.len() + 1));
        for n in lengths {
            if let Some(mut found) = fit(rest, chars, &kana[n..]) {
                found.insert(0, Ruby { range: range.clone(), kana: kana[..n].iter().collect() });
                return Some(found);
            }
        }
        None
    }

    fit(&runs, &chars, &kana)
        .unwrap_or_else(|| vec![Ruby { range: 0..chars.len(), kana: kana.iter().collect() }])
}

/// The sentence around a word, for use as context on a card.
pub fn sentence(text: &str, word: &Range<usize>) -> String {
    let chars: Vec<char> = text.chars().collect();
    let ends = |c: &char| matches!(c, '。' | '！' | '？' | '!' | '?' | '\n');
    let start = chars[..word.start].iter().rposition(ends).map_or(0, |i| i + 1);
    let end = chars[word.end..].iter().position(ends).map_or(chars.len(), |i| word.end + i + 1);
    let sentence: String = chars[start..end].iter().collect();
    sentence.trim().trim_start_matches(['」', '』', '）']).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Vec<(String, String, String)> {
        let analyser = Analyser::new().unwrap();
        let chars: Vec<char> = text.chars().collect();
        analyser
            .words(text, &mut Dictionary::default())
            .into_iter()
            .map(|w| {
                let ruby: Vec<String> = w
                    .ruby
                    .iter()
                    .map(|r| format!("{}={}", chars[r.range.clone()].iter().collect::<String>(), r.kana))
                    .collect();
                (w.lemma, w.reading, ruby.join(" "))
            })
            .collect()
    }

    fn check(text: &str, expected: &[(&str, &str, &str)]) {
        let found = read(text);
        let found: Vec<_> = found.iter().map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str())).collect();
        assert_eq!(found, expected, "{text}");
    }

    #[test]
    fn puts_kana_only_over_kanji() {
        let kana = |s, r| align(s, r).into_iter().map(|r| (r.range, r.kana)).collect::<Vec<_>>();
        assert_eq!(kana("取り戻す", "とりもどす"), [(0..1, "と".into()), (2..3, "もど".into())]);
        assert_eq!(kana("お母さん", "おかあさん"), [(1..2, "かあ".into())]);
        assert_eq!(kana("一ヶ月", "いっかげつ"), [(0..3, "いっかげつ".into())]);
        assert_eq!(kana("今日", "きょう"), [(0..2, "きょう".into())]);
    }

    #[test]
    fn joins_words_the_lexicon_splits() {
        check(
            "勇者よ、魔王を倒して世界に平和を取り戻してくれ。",
            &[
                ("勇者", "ゆうしゃ", "勇者=ゆうしゃ"),
                ("魔王", "まおう", "魔王=まおう"),
                ("倒す", "たおす", "倒=たお"),
                ("世界", "せかい", "世界=せかい"),
                ("平和", "へいわ", "平和=へいわ"),
                ("取り戻す", "とりもどす", "取=と 戻=もど"),
            ],
        );
    }

    #[test]
    fn handles_inflected_and_irregular_words() {
        check("明日来なかった", &[("明日", "あした", "明日=あした"), ("来る", "くる", "来=こ")]);
        check("美しい花が咲いた", &[("美しい", "うつくしい", "美=うつく"), ("花", "はな", "花=はな"), ("咲く", "さく", "咲=さ")]);
        check("泣いていた事", &[("泣く", "なく", "泣=な"), ("事", "こと", "事=こと")]);
        check("女の子が一人いた", &[("女の子", "おんなのこ", "女=おんな 子=こ"), ("一人", "ひとり", "一人=ひとり")]);
    }

    #[test]
    fn picks_the_sentence_around_a_word() {
        assert_eq!(sentence("雨だ。傘を持つ。行こう", &(3..4)), "傘を持つ。");
    }
}

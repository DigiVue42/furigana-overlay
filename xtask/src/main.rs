//! Turns the files fetched by `scripts/fetch-sources.sh` into the compact
//! assets that are compiled into the app.
//!
//! Usage: cargo run -p xtask --release -- [sources-dir] [assets-dir]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Cursor;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};

const BLOCK_BYTES: usize = 48 * 1024;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let sources = args.next().unwrap_or_else(|| "sources".into());
    let assets = args.next().unwrap_or_else(|| "assets".into());
    let (sources, assets) = (Path::new(&sources), Path::new(&assets));
    fs::create_dir_all(assets)?;

    for (from, to) in [
        ("PP-OCRv6_det_small.onnx", "detect.onnx"),
        ("PP-OCRv6_rec_small.onnx", "recognise.onnx"),
    ] {
        fs::copy(sources.join(from), assets.join(to)).with_context(|| from.to_string())?;
    }
    let ipadic = sources.join("ipadic");
    std::thread::scope(|scope| {
        let steps = [
            scope.spawn(|| build_lexicon(&ipadic, assets)),
            scope.spawn(|| build_words(sources, assets)),
            scope.spawn(|| build_examples(sources, assets)),
            scope.spawn(|| build_kanji(sources, assets)),
        ];
        steps.into_iter().try_for_each(|step| step.join().expect("a build step panicked"))
    })
}

fn is_kanji(c: char) -> bool {
    matches!(c, '々' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{3134F}')
}

/// Writes a sorted key/value file made of independently compressed blocks, so
/// the app can look one key up without unpacking the rest.
fn write_store(path: &Path, entries: &BTreeMap<String, String>) -> Result<()> {
    let mut blocks: Vec<(String, Vec<u8>)> = Vec::new();
    for (key, value) in entries {
        if blocks.last().is_none_or(|(_, raw)| raw.len() >= BLOCK_BYTES) {
            blocks.push((key.clone(), Vec::new()));
        }
        let raw = &mut blocks.last_mut().unwrap().1;
        raw.extend((key.len() as u16).to_le_bytes());
        raw.extend(key.as_bytes());
        raw.extend((value.len() as u32).to_le_bytes());
        raw.extend(value.as_bytes());
    }
    let (mut index, mut data) = (Vec::new(), Vec::new());
    for (first, raw) in &blocks {
        let packed = zstd::encode_all(&raw[..], 19)?;
        index.extend((first.len() as u16).to_le_bytes());
        index.extend(first.as_bytes());
        index.extend((data.len() as u32).to_le_bytes());
        index.extend((packed.len() as u32).to_le_bytes());
        data.extend(packed);
    }
    let mut out = b"FBS1".to_vec();
    out.extend((blocks.len() as u32).to_le_bytes());
    out.extend((index.len() as u32).to_le_bytes());
    out.extend(index);
    out.extend(data);
    fs::write(path, &out)?;
    println!("{}: {} keys, {} KB", path.display(), entries.len(), out.len() / 1024);
    Ok(())
}

fn build_lexicon(ipadic: &Path, assets: &Path) -> Result<()> {
    let read = |path: &Path| -> Result<String> {
        let bytes = fs::read(path).with_context(|| path.display().to_string())?;
        Ok(encoding_rs::EUC_JP.decode(&bytes).0.into_owned())
    };
    // Only the part of speech, base form and reading are used by the app.
    let trim = |line: &str| -> String {
        let f: Vec<&str> = line.split(',').collect();
        let (base, reading) = if f.len() > 11 { (f[10], f[11]) } else { ("*", "*") };
        format!("{},{},{},{},{},{},{},{base},{reading}\n", f[0], f[1], f[2], f[3], f[4], f[5], f[6])
    };
    let mut files: Vec<_> = fs::read_dir(ipadic)?.filter_map(|e| Some(e.ok()?.path())).collect();
    files.sort();
    let mut lexicon = String::new();
    for path in files.iter().filter(|p| p.extension().is_some_and(|e| e == "csv")) {
        for line in read(path)?.lines() {
            // Entries with quoted commas are symbols, which have no reading.
            // いた事 (as in 泣いていた事) is a mistake in the lexicon.
            if !line.contains('"') && !line.starts_with("いた事,") {
                lexicon.push_str(&trim(line));
            }
        }
    }
    let unknown: String = read(&ipadic.join("unk.def"))?.lines().map(trim).collect();
    let dictionary = vibrato::SystemDictionaryBuilder::from_readers(
        Cursor::new(lexicon),
        Cursor::new(read(&ipadic.join("matrix.def"))?),
        Cursor::new(read(&ipadic.join("char.def"))?),
        Cursor::new(unknown),
    )?;
    let mut raw = Vec::new();
    dictionary.write(&mut raw)?;
    let packed = zstd::encode_all(&raw[..], 19)?;
    println!("lexicon: {} KB raw, {} KB packed", raw.len() / 1024, packed.len() / 1024);
    fs::write(assets.join("lexicon.zst"), packed)?;
    Ok(())
}

fn load_shards(dir: &Path) -> Result<BTreeMap<String, Value>> {
    let index: Value = serde_json::from_slice(&fs::read(dir.join("index.json"))?)?;
    let mut all = BTreeMap::new();
    for shard in index["shards"].as_array().context("index.json has no shards")? {
        let path = dir.join(shard["file"].as_str().context("shard without a file")?);
        let part: BTreeMap<String, Value> = serde_json::from_slice(&fs::read(path)?)?;
        all.extend(part);
    }
    Ok(all)
}

/// Joins the first few senses. Each sense is `[part of speech, text, note?]`.
fn senses(value: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for sense in value.as_array().into_iter().flatten() {
        if let Some(text) = sense[1].as_str().map(|t| t.trim().to_string())
            && !text.is_empty()
            && !out.contains(&text)
        {
            out.push(text);
        }
    }
    out.truncate(3);
    out
}

fn build_words(sources: &Path, assets: &Path) -> Result<()> {
    let entries = load_shards(&sources.join("langle-ja/entries"))?;
    let spellings = load_shards(&sources.join("langle-ja/spellings"))?;
    let english = load_shards(&sources.join("langle-en"))?;

    // Korean and Vietnamese records are `[senses, source index]`.
    let translations = |folder: &str| -> Result<(BTreeMap<String, Value>, Option<u64>)> {
        let dir = sources.join(folder);
        let index: Value = serde_json::from_slice(&fs::read(dir.join("index.json"))?)?;
        let ai = index["sources"]
            .as_array()
            .and_then(|s| s.iter().position(|name| name == "ai"))
            .map(|i| i as u64);
        Ok((load_shards(&dir)?, ai))
    };
    let (korean, korean_ai) = translations("langle-ko")?;
    let (vietnamese, vietnamese_ai) = translations("langle-vi")?;

    let mut words = BTreeMap::new();
    let mut by_spelling: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (spelling, ids) in &spellings {
        for id in ids.as_array().into_iter().flatten().filter_map(Value::as_str) {
            by_spelling.entry(spelling.clone()).or_default().insert(id.to_string());
        }
    }
    for (id, entry) in &entries {
        // Homographs are told apart by a suffix such as "（2）".
        let headword = id.split('（').next().unwrap_or(id);
        by_spelling.entry(headword.to_string()).or_default().insert(id.clone());
        for alternative in entry[0].as_array().into_iter().flatten().filter_map(Value::as_str) {
            by_spelling.entry(alternative.to_string()).or_default().insert(id.clone());
        }
        let (ko, vi) = (korean.get(id), vietnamese.get(id));
        words.insert(
            id.clone(),
            json!({
                "r": entry[2],
                "en": english.get(id).map(senses).unwrap_or_default(),
                "ko": ko.map(|v| senses(&v[0])).unwrap_or_default(),
                "vi": vi.map(|v| senses(&v[0])).unwrap_or_default(),
                "ka": ko.is_some_and(|v| korean_ai.is_some() && v[1].as_u64() == korean_ai),
                "va": vi.is_some_and(|v| vietnamese_ai.is_some() && v[1].as_u64() == vietnamese_ai),
            })
            .to_string(),
        );
    }
    write_store(&assets.join("words.bin"), &words)?;

    by_spelling.retain(|spelling, ids| {
        ids.retain(|id| entries.contains_key(id));
        !ids.is_empty() && spelling.chars().any(is_kanji)
    });
    let spelling_store: BTreeMap<String, String> = by_spelling
        .iter()
        .map(|(spelling, ids)| Ok((spelling.clone(), serde_json::to_string(ids)?)))
        .collect::<Result<_>>()?;
    write_store(&assets.join("spellings.bin"), &spelling_store)?;

    // The recogniser also knows Chinese-only characters. Limiting it to these
    // stops it from answering 擊 where a Japanese text has 撃.
    let mut characters: BTreeSet<char> = by_spelling.keys().flat_map(|s| s.chars()).filter(|c| is_kanji(*c)).collect();
    let db = rusqlite::Connection::open(sources.join("jamdict.db"))?;
    let mut everyday = db.prepare("SELECT literal FROM character WHERE freq IS NOT NULL OR CAST(grade AS INTEGER) BETWEEN 1 AND 9")?;
    for literal in everyday.query_map([], |row| row.get::<_, String>(0))? {
        characters.extend(literal?.chars());
    }
    fs::write(assets.join("characters.txt"), characters.iter().collect::<String>())?;
    println!("characters: {}", characters.len());

    // Other forms the recogniser may answer with, next to the Japanese form.
    let forms = |file: &str| -> Result<Vec<(char, Vec<char>)>> {
        let text = fs::read_to_string(sources.join("opencc/data").join(file))?;
        Ok(text
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .filter_map(|(from, to)| Some((from.chars().next()?, to.split(' ').filter_map(|t| t.chars().next()).collect())))
            .collect())
    };
    let modern: HashMap<char, char> =
        forms("JPShinjitaiCharactersRev.txt")?.into_iter().filter_map(|(old, new)| Some((old, *new.first()?))).collect();
    let mut variants: BTreeMap<char, char> = modern.iter().map(|(old, new)| (*old, *new)).collect();
    for (simplified, traditional) in forms("STCharacters.txt")? {
        for form in traditional {
            variants.entry(simplified).or_insert(*modern.get(&form).unwrap_or(&form));
        }
    }
    variants.retain(|form, japanese| !characters.contains(form) && characters.contains(japanese));
    let pairs: String = variants.iter().map(|(form, japanese)| format!("{form}{japanese}\n")).collect();
    fs::write(assets.join("variants.txt"), pairs)?;
    println!("variants: {}", variants.len());
    Ok(())
}

fn build_examples(sources: &Path, assets: &Path) -> Result<()> {
    struct Example {
        score: i32,
        reading: String,
        japanese: String,
        english: String,
        id: String,
    }
    let text = fs::read_to_string(sources.join("examples.utf"))?;
    let mut found: HashMap<String, Vec<Example>> = HashMap::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let Some(a) = line.strip_prefix("A: ") else { continue };
        let Some(b) = lines.next().and_then(|l| l.strip_prefix("B: ")) else { continue };
        let Some((japanese, rest)) = a.split_once('\t') else { continue };
        let Some((english, id)) = rest.rsplit_once("#ID=") else { continue };
        // The number is "<English id>_<Japanese id>" on tatoeba.org.
        let id = id.trim().rsplit('_').next().unwrap_or_default();
        let length = japanese.chars().count() as i32;
        for word in b.split_whitespace() {
            let end = word.find(['(', '[', '{', '~', '|']).unwrap_or(word.len());
            let headword = &word[..end];
            if !headword.chars().any(is_kanji) {
                continue;
            }
            let reading = word
                .split_once('(')
                .and_then(|(_, r)| r.split_once(')'))
                .map(|(r, _)| r)
                .filter(|r| !r.starts_with('#'))
                .unwrap_or_default();
            // Prefer sentences marked as good examples, then ones of a
            // comfortable length.
            let score = if word.ends_with('~') { 100 } else { 0 } - (length - 16).abs();
            found.entry(headword.to_string()).or_default().push(Example {
                score,
                reading: reading.to_string(),
                japanese: japanese.to_string(),
                english: english.trim().to_string(),
                id: id.to_string(),
            });
        }
    }
    let mut store = BTreeMap::new();
    for (headword, mut examples) in found {
        examples.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
        let mut kept: Vec<Value> = Vec::new();
        let mut per_reading: HashMap<&str, usize> = HashMap::new();
        let mut seen = BTreeSet::new();
        for e in &examples {
            let count = per_reading.entry(&e.reading).or_default();
            if *count < 2 && seen.insert(&e.japanese) {
                *count += 1;
                kept.push(json!([e.reading, e.japanese, e.english, e.id]));
            }
        }
        store.insert(headword, Value::from(kept).to_string());
    }
    write_store(&assets.join("examples.bin"), &store)
}

fn build_kanji(sources: &Path, assets: &Path) -> Result<()> {
    let db = rusqlite::Connection::open(sources.join("jamdict.db"))?;
    let mut kanji: BTreeMap<String, HashMap<&str, Vec<String>>> = BTreeMap::new();
    let mut add = |literal: String, field: &'static str, value: String| {
        let values = kanji.entry(literal).or_default().entry(field).or_default();
        if !value.is_empty() && !values.contains(&value) {
            values.push(value);
        }
    };
    let mut readings = db.prepare(
        "SELECT c.literal, r.r_type, r.value FROM reading r
         JOIN rm_group g ON g.ID = r.gid JOIN character c ON c.ID = g.cid ORDER BY r.rowid",
    )?;
    let mut rows = readings.query([])?;
    while let Some(row) = rows.next()? {
        let field = match row.get::<_, String>(1)?.as_str() {
            "ja_on" => "on",
            "ja_kun" => "kun",
            "korean_h" => "ko",
            "vietnam" => "vi",
            _ => continue,
        };
        add(row.get(0)?, field, row.get(2)?);
    }
    let mut meanings = db.prepare(
        "SELECT c.literal, m.value FROM meaning m
         JOIN rm_group g ON g.ID = m.gid JOIN character c ON c.ID = g.cid
         WHERE m.m_lang = '' ORDER BY m.rowid",
    )?;
    let mut rows = meanings.query([])?;
    while let Some(row) = rows.next()? {
        add(row.get(0)?, "en", row.get(1)?);
    }
    let store = kanji
        .iter()
        .map(|(literal, fields)| Ok((literal.clone(), serde_json::to_string(fields)?)))
        .collect::<Result<_>>()?;
    write_store(&assets.join("kanji.bin"), &store)
}

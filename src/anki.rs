//! Writes an Anki package (.apkg) that Anki imports directly.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use serde_json::json;
use sha1::{Digest, Sha1};

use crate::dict::Dictionary;
use crate::store::{self, Entry, Settings};
use crate::text::{align, is_kanji};

/// Fixed so that later exports reuse the same note type.
const MODEL_ID: i64 = 1_735_200_417_301;
const FIELDS: [&str; 12] = [
    "Word", "Furigana", "Reading", "English", "Korean", "Vietnamese", "Kanji", "Context", "Source", "Example",
    "ExampleEnglish", "ExampleLink",
];

const FRONT: &str = r#"<div class="word" lang="ja">{{Word}}</div>
{{#Context}}<div class="context" lang="ja">{{Context}}</div>{{/Context}}"#;

const BACK: &str = r#"<div class="word" lang="ja">{{furigana:Furigana}}</div>
<div class="reading" lang="ja">{{Reading}}</div>
<table class="meanings">
{{#English}}<tr><th>English</th><td>{{English}}</td></tr>{{/English}}
{{#Korean}}<tr><th>한국어</th><td lang="ko">{{Korean}}</td></tr>{{/Korean}}
{{#Vietnamese}}<tr><th>Tiếng Việt</th><td lang="vi">{{Vietnamese}}</td></tr>{{/Vietnamese}}
</table>
{{#Kanji}}<div class="kanji">{{Kanji}}</div>{{/Kanji}}
{{#Context}}<div class="context" lang="ja">{{Context}}{{#Source}}<div class="source">{{Source}}</div>{{/Source}}</div>{{/Context}}
{{#Example}}<div class="example"><div lang="ja">{{Example}}</div><div>{{ExampleEnglish}}</div><div class="source">{{ExampleLink}}</div></div>{{/Example}}"#;

const CSS: &str = r#".card { font-family: "Hiragino Sans", "Yu Gothic UI", "Noto Sans CJK JP", "Noto Sans JP", sans-serif; font-size: 18px; line-height: 1.6; text-align: center; color: #1f2430; background: #fbfaf7; }
.word { font-size: 46px; line-height: 1.7; }
.word rt { font-size: 18px; color: #b3402a; }
.reading { font-size: 22px; color: #5a6072; }
.meanings { margin: 16px auto; text-align: left; border-spacing: 14px 4px; }
.meanings th { font-weight: normal; font-size: 14px; color: #7a8092; vertical-align: top; padding-top: 3px; white-space: nowrap; }
.kanji { font-size: 16px; color: #5a6072; margin: 12px 0; }
.kanji b { font-size: 22px; color: #1f2430; font-weight: normal; }
.context, .example { max-width: 32em; margin: 18px auto 0; }
.context b { color: #b3402a; font-weight: normal; }
.source, .source a { font-size: 13px; color: #7a8092; }
.ai { font-size: 11px; color: #7a8092; }
.nightMode.card, .nightMode .card { color: #e8e6e0; background: #22242b; }
.nightMode .kanji b { color: #e8e6e0; }
.nightMode .word rt, .nightMode .context b { color: #f0937c; }"#;

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Anki's own furigana notation, where a space starts each kanji group.
fn furigana(lemma: &str, reading: &str) -> String {
    let chars: Vec<char> = lemma.chars().collect();
    let mut out = String::new();
    let mut at = 0;
    for ruby in align(lemma, reading) {
        out.extend(&chars[at..ruby.range.start]);
        out.push(' ');
        out.extend(&chars[ruby.range.clone()]);
        out.push_str(&format!("[{}]", ruby.kana));
        at = ruby.range.end;
    }
    out.extend(&chars[at..]);
    out.trim().to_string()
}

fn meaning(senses: &[String], ai: bool) -> String {
    let text: Vec<String> = senses.iter().map(|s| escape(s)).collect();
    let mark = if ai && !text.is_empty() { r#" <span class="ai">(AI)</span>"# } else { "" };
    match text.len() {
        0 | 1 => format!("{}{mark}", text.concat()),
        _ => {
            let numbered: Vec<String> = text.iter().enumerate().map(|(i, s)| format!("{}. {s}", i + 1)).collect();
            format!("{}{mark}", numbered.join("<br>"))
        }
    }
}

fn note_fields(entry: &Entry, dictionary: &mut Dictionary, settings: &Settings) -> [String; FIELDS.len()] {
    let shown = settings.card_languages.unwrap_or(settings.languages);
    let word = dictionary.word(&entry.lemma, &entry.reading).unwrap_or_default();
    let when = |on: bool, text: String| if on { text } else { String::new() };
    let kanji: Vec<String> = entry
        .lemma
        .chars()
        .filter(|c| is_kanji(*c))
        .filter_map(|c| {
            let k = dictionary.kanji(c)?;
            let mut parts = Vec::new();
            if shown.english {
                parts.extend(k.english.iter().take(2).cloned());
            }
            if shown.korean {
                parts.extend(k.korean.first().cloned());
            }
            if shown.vietnamese {
                parts.push(k.vietnamese.iter().take(2).cloned().collect::<Vec<_>>().join("/"));
            }
            Some(format!("<b lang=\"ja\">{c}</b> {}", escape(&parts.join(", "))))
        })
        .collect();
    let example = dictionary.example(&entry.lemma, &entry.reading);
    let context = escape(&entry.sentence).replacen(
        &escape(&entry.surface),
        &format!("<b>{}</b>", escape(&entry.surface)),
        1,
    );
    let (example, example_english, link) = example.map_or_else(Default::default, |e| {
        let link = format!(r#"<a href="https://tatoeba.org/sentences/show/{0}">Tatoeba #{0}</a>"#, e.id);
        (escape(&e.japanese), escape(&e.english), link)
    });
    [
        escape(&entry.lemma),
        escape(&furigana(&entry.lemma, &entry.reading)),
        escape(&entry.reading),
        when(shown.english, meaning(&word.english, false)),
        when(shown.korean, meaning(&word.korean, word.korean_ai)),
        when(shown.vietnamese, meaning(&word.vietnamese, word.vietnamese_ai)),
        kanji.join(" &nbsp; "),
        context,
        escape(&entry.source),
        example,
        when(shown.english, example_english),
        link,
    ]
}

fn hash(text: &str) -> [u8; 20] {
    Sha1::digest(text.as_bytes()).into()
}

/// Exports the words to a new file in the export folder.
pub fn export_today(entries: &[Entry], dictionary: &mut Dictionary, settings: &Settings) -> Result<PathBuf> {
    let folder = store::export_dir();
    std::fs::create_dir_all(&folder).with_context(|| format!("could not create {}", folder.display()))?;
    let day = store::date(store::now());
    let path = (1..)
        .map(|n| if n == 1 { format!("Japanese {day}.apkg") } else { format!("Japanese {day} ({n}).apkg") })
        .map(|name| folder.join(name))
        .find(|path| !path.exists())
        .expect("there is always another number");
    export(&path, entries, dictionary, settings, store::now())?;
    Ok(path)
}

/// Exports one card per entry. Importing a later export updates the cards that
/// already exist instead of adding them twice.
pub fn export(path: &Path, entries: &[Entry], dictionary: &mut Dictionary, settings: &Settings, now: u64) -> Result<()> {
    let scratch = path.with_extension("anki2.part");
    let _ = std::fs::remove_file(&scratch);
    let written = write_collection(&scratch, entries, dictionary, settings, now as i64)
        .and_then(|()| Ok(std::fs::read(&scratch)?));
    let _ = std::fs::remove_file(&scratch);
    let collection = written?;

    let mut zip = zip::ZipWriter::new(File::create(path)?);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("collection.anki2", options)?;
    zip.write_all(&collection)?;
    zip.start_file("media", options)?;
    zip.write_all(b"{}")?;
    zip.finish()?;
    Ok(())
}

fn write_collection(
    path: &Path,
    entries: &[Entry],
    dictionary: &mut Dictionary,
    settings: &Settings,
    now: i64,
) -> Result<()> {
    let mut db = Connection::open(path)?;
    db.execute_batch(
        "CREATE TABLE col (id integer primary key, crt integer not null, mod integer not null, scm integer not null,
           ver integer not null, dty integer not null, usn integer not null, ls integer not null, conf text not null,
           models text not null, decks text not null, dconf text not null, tags text not null);
         CREATE TABLE notes (id integer primary key, guid text not null, mid integer not null, mod integer not null,
           usn integer not null, tags text not null, flds text not null, sfld integer not null, csum integer not null,
           flags integer not null, data text not null);
         CREATE TABLE cards (id integer primary key, nid integer not null, did integer not null, ord integer not null,
           mod integer not null, usn integer not null, type integer not null, queue integer not null,
           due integer not null, ivl integer not null, factor integer not null, reps integer not null,
           lapses integer not null, left integer not null, odue integer not null, odid integer not null,
           flags integer not null, data text not null);
         CREATE TABLE revlog (id integer primary key, cid integer not null, usn integer not null, ease integer not null,
           ivl integer not null, lastIvl integer not null, factor integer not null, time integer not null,
           type integer not null);
         CREATE TABLE graves (usn integer not null, oid integer not null, type integer not null);
         CREATE INDEX ix_notes_usn on notes (usn);
         CREATE INDEX ix_cards_usn on cards (usn);
         CREATE INDEX ix_revlog_usn on revlog (usn);
         CREATE INDEX ix_cards_nid on cards (nid);
         CREATE INDEX ix_cards_sched on cards (did, queue, due);
         CREATE INDEX ix_revlog_cid on revlog (cid);
         CREATE INDEX ix_notes_csum on notes (csum);",
    )?;

    let name = if settings.deck.trim().is_empty() { "Furigana Overlay" } else { settings.deck.trim() };
    let digest = hash(name);
    // Anki deck ids are millisecond timestamps; stay inside that range.
    let deck_id = 1_600_000_000_000 + i64::from(u32::from_le_bytes(digest[..4].try_into()?));
    let deck = |id: i64, name: &str| {
        json!({"id": id, "name": name, "mod": now, "usn": -1, "desc": "", "dyn": 0, "conf": 1, "collapsed": false,
               "browserCollapsed": false, "extendNew": 0, "extendRev": 0, "newToday": [0, 0], "revToday": [0, 0],
               "lrnToday": [0, 0], "timeToday": [0, 0]})
    };
    let fields: Vec<_> = FIELDS
        .iter()
        .enumerate()
        .map(|(i, name)| json!({"name": name, "ord": i, "sticky": false, "rtl": false, "font": "Arial", "size": 20, "media": []}))
        .collect();
    let models = json!({ MODEL_ID.to_string(): {
        "id": MODEL_ID, "name": "Furigana Overlay", "type": 0, "mod": now, "usn": -1, "sortf": 0, "did": deck_id,
        "tmpls": [{"name": "Reading and meaning", "ord": 0, "qfmt": FRONT, "afmt": BACK, "bqfmt": "", "bafmt": "", "did": null}],
        "flds": fields, "css": CSS, "latexPre": "", "latexPost": "", "tags": [], "vers": [], "req": [[0, "any", [0]]],
    }});
    let mut decks = HashMap::from([("1".to_string(), deck(1, "Default"))]);
    decks.insert(deck_id.to_string(), deck(deck_id, name));
    let conf = json!({"nextPos": entries.len() + 1, "estTimes": true, "activeDecks": [1], "sortType": "noteFld",
        "timeLim": 0, "sortBackwards": false, "addToCur": true, "curDeck": 1, "newBury": true, "newSpread": 0,
        "dueCounts": true, "curModel": MODEL_ID.to_string(), "collapseTime": 1200});
    let dconf = json!({"1": {"id": 1, "name": "Default", "mod": 0, "usn": 0, "maxTaken": 60, "autoplay": true,
        "timer": 0, "replayq": true, "dyn": false,
        "new": {"bury": true, "delays": [1, 10], "initialFactor": 2500, "ints": [1, 4, 7], "order": 1, "perDay": 20},
        "rev": {"bury": true, "ease4": 1.3, "fuzz": 0.05, "ivlFct": 1, "maxIvl": 36500, "perDay": 200},
        "lapse": {"delays": [10], "leechAction": 0, "leechFails": 8, "minInt": 1, "mult": 0}}});

    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO col VALUES (1, ?1, ?2, ?2, 11, 0, 0, 0, ?3, ?4, ?5, ?6, '{}')",
        params![
            now - now % 86400,
            now * 1000,
            conf.to_string(),
            models.to_string(),
            serde_json::to_string(&decks)?,
            dconf.to_string()
        ],
    )?;
    for (i, entry) in entries.iter().enumerate() {
        let id = now * 1000 + i as i64;
        let fields = note_fields(entry, dictionary, settings);
        let guid: String = hash(&entry.key())[..8].iter().map(|b| format!("{b:02x}")).collect();
        let checksum = u32::from_be_bytes(hash(&fields[0])[..4].try_into()?);
        tx.execute(
            "INSERT INTO notes VALUES (?1, ?2, ?3, ?4, -1, ' furigana-overlay ', ?5, ?6, ?7, 0, '')",
            params![id, guid, MODEL_ID, now, fields.join("\x1f"), fields[0], checksum],
        )?;
        tx.execute(
            "INSERT INTO cards VALUES (?1, ?1, ?2, 0, ?3, -1, 0, 0, ?4, 0, 0, 0, 0, 0, 0, 0, 0, '')",
            params![id, deck_id, now, i as i64 + 1],
        )?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_furigana_in_anki_notation() {
        assert_eq!(furigana("取り戻す", "とりもどす"), "取[と]り 戻[もど]す");
        assert_eq!(furigana("お母さん", "おかあさん"), "お 母[かあ]さん");
    }

    #[test]
    fn fills_in_every_field() {
        let entry = Entry {
            lemma: "取り戻す".into(),
            reading: "とりもどす".into(),
            surface: "取り戻し".into(),
            sentence: "平和を取り戻してくれ。".into(),
            source: "RPG <1>".into(),
            times_seen: 1,
            last_seen: 0,
        };
        let fields = note_fields(&entry, &mut Dictionary::default(), &Settings::default());
        assert!(fields.iter().all(|f| !f.is_empty()), "{fields:#?}");
        assert_eq!(fields[7], "平和を<b>取り戻し</b>てくれ。");
        assert_eq!(fields[8], "RPG &lt;1&gt;");
    }
}

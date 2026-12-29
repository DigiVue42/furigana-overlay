//! What the app remembers: the words of this session, which words and kanji are
//! known, and the settings. Everything stays in local files.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::colour::Rgb;
use crate::text::is_kanji;

/// A word met in this session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub lemma: String,
    pub reading: String,
    /// How the word was written where it was first seen, such as 食べた.
    pub surface: String,
    pub sentence: String,
    /// Title of the window it was first seen in.
    pub source: String,
    pub times_seen: u32,
    /// Seconds since 1970 when it was last read; 0 in logs from before 0.0.2.
    #[serde(default)]
    pub last_seen: u64,
}

impl Entry {
    pub fn key(&self) -> String {
        word_key(&self.lemma, &self.reading)
    }
}

pub fn word_key(lemma: &str, reading: &str) -> String {
    format!("{lemma}\t{reading}")
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// Seconds since 1970.
    pub started: u64,
    pub entries: Vec<Entry>,
    /// Words the person removed, usually misreadings.
    pub removed: HashSet<String>,
    #[serde(skip)]
    counted: HashSet<(String, String)>,
}

impl Session {
    pub fn new() -> Session {
        Session { started: now(), ..Default::default() }
    }

    /// Adds a word, or counts it again if it turned up in a new sentence. The
    /// word read last is always the last entry.
    pub fn record(&mut self, seen: Entry) {
        let key = seen.key();
        if self.removed.contains(&key) {
            return;
        }
        let new_sentence = self.counted.insert((key, seen.sentence.clone()));
        let mut entry = match self.entries.iter().position(|e| e.lemma == seen.lemma && e.reading == seen.reading) {
            Some(known) => self.entries.remove(known),
            None => seen,
        };
        entry.times_seen += u32::from(new_sentence);
        entry.last_seen = now();
        self.entries.push(entry);
    }

    /// Starts over with only the words that are known.
    pub fn clear(&mut self, known: &Known) {
        let mut entries = std::mem::take(&mut self.entries);
        entries.retain(|e| known.covers(&e.lemma, &e.reading));
        *self = Session { entries, ..Session::new() };
    }

    pub fn remove(&mut self, key: &str) {
        self.entries.retain(|e| e.key() != key);
        self.removed.insert(key.to_string());
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Known {
    pub words: BTreeSet<String>,
    pub kanji: BTreeSet<char>,
}

impl Known {
    /// A word needs no furigana once it, or every kanji in it, is marked known.
    pub fn covers(&self, lemma: &str, reading: &str) -> bool {
        let mut kanji = lemma.chars().filter(|c| is_kanji(*c)).peekable();
        self.words.contains(&word_key(lemma, reading))
            || (kanji.peek().is_some() && kanji.all(|c| self.kanji.contains(&c)))
    }
}

/// Name of the file with known words and kanji.
pub const KNOWN: &str = "known.json";

/// Reads the known words of another copy of the app: from the file itself, or
/// from the folder that it or its "data" folder is in.
pub fn read_known(path: &Path) -> Result<Known> {
    let places = [path.to_path_buf(), path.join(KNOWN), path.join("data").join(KNOWN)];
    let file = places.iter().find(|p| p.is_file()).with_context(|| format!("there is no {KNOWN} in {}", path.display()))?;
    let text = fs::read_to_string(file).with_context(|| format!("could not open {}", file.display()))?;
    let not_known_words = || format!("{} does not hold known words", file.display());
    let value: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).with_context(not_known_words)?;
    if value.get("words").is_none() && value.get("kanji").is_none() {
        bail!(not_known_words());
    }
    let mut known: Known = serde_json::from_value(value).with_context(not_known_words)?;
    known.words.retain(|key| key.split_once('\t').is_some_and(|(lemma, reading)| !lemma.is_empty() && !reading.is_empty()));
    known.kanji.retain(|&c| is_kanji(c));
    Ok(known)
}

/// Writes the known words to a file that another copy of the app can import.
pub fn write_known(file: &Path, known: &Known) -> Result<()> {
    fs::write(file, serde_json::to_string_pretty(known)?).with_context(|| format!("could not write {}", file.display()))
}

/// Languages that meanings are given in.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Languages {
    pub english: bool,
    pub korean: bool,
    pub vietnamese: bool,
}

impl Default for Languages {
    fn default() -> Self {
        Languages { english: true, korean: true, vietnamese: true }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Furigana height as a share of the text height.
    pub size: f32,
    /// Colour of the furigana; `None` matches the text they belong to.
    pub text_colour: Option<Rgb>,
    /// Colour behind them; `None` matches the page.
    pub background: Option<Rgb>,
    /// How solid the colour behind them is, from 0 to 1.
    pub opacity: f32,
    /// The switch that `opacity` replaced in 0.0.3.
    #[serde(skip_serializing)]
    pub patch: Option<bool>,
    /// Read the subtitles of films ahead.
    pub read_ahead: bool,
    /// Meanings shown in the lists.
    #[serde(flatten)]
    pub languages: Languages,
    /// Meanings on Anki cards; `None` is the same as in the lists.
    pub card_languages: Option<Languages>,
    pub deck: String,
    /// How many words the "Most recent" list shows.
    pub recent: usize,
    /// Key that switches the overlay on and off, such as "control+shift+KeyF".
    pub toggle_key: Option<String>,
}

/// Furigana heights that can be chosen, as a share of the text height.
pub const SIZE: std::ops::RangeInclusive<f32> = 0.2..=1.0;

/// Lengths the "Most recent" list can have.
pub const RECENT: std::ops::RangeInclusive<usize> = 5..=20;

impl Default for Settings {
    fn default() -> Self {
        Settings {
            size: 0.5,
            text_colour: None,
            background: None,
            opacity: 1.0,
            patch: None,
            read_ahead: true,
            languages: Languages::default(),
            card_languages: None,
            deck: "Japanese::Furigana Overlay".into(),
            recent: 10,
            toggle_key: None,
        }
    }
}

impl Settings {
    pub fn load() -> Settings {
        Settings::checked(load("settings.json"))
    }

    /// Brings settings from older versions, edited by hand or sent by a phone
    /// within their limits.
    pub fn checked(mut settings: Settings) -> Settings {
        if settings.patch.take() == Some(false) {
            settings.opacity = 0.0;
        }
        settings.opacity = settings.opacity.clamp(0.0, 1.0);
        settings.size = settings.size.clamp(*SIZE.start(), *SIZE.end());
        settings.recent = settings.recent.clamp(*RECENT.start(), *RECENT.end());
        settings
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Year, month and day (UTC) of a time in seconds since 1970.
pub fn date(seconds: u64) -> String {
    // Howard Hinnant's civil-from-days algorithm.
    let z = (seconds / 86400) as i64 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{:02}", doy - (153 * mp + 2) / 5 + 1)
}

fn home() -> PathBuf {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(name).map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// The folder the program is in. On macOS, the folder the .app is in.
fn app_dir() -> Option<PathBuf> {
    let program = std::env::current_exe().ok()?;
    let bundle = program.ancestors().find(|p| p.extension().is_some_and(|e| e == "app"));
    Some(bundle.unwrap_or(&program).parent()?.to_path_buf())
}

/// The person's own folder, for when the app folder cannot be written to.
/// Version 0.1.0 kept everything here.
fn personal_dir() -> PathBuf {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map_or_else(home, PathBuf::from).join("Furigana Overlay")
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support/Furigana Overlay")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map_or_else(|| home().join(".local/share"), PathBuf::from)
            .join("furigana-overlay")
    }
}

/// Creates the folder if needed and checks that files can be written there.
fn prepare(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    let test = dir.join(".write-test");
    fs::write(&test, "").with_context(|| format!("could not write to {}", dir.display()))?;
    let _ = fs::remove_file(test);
    Ok(())
}

const FILES: [&str; 4] = ["session.json", "known.json", "settings.json", "phone.json"];

fn has_data(dir: &Path) -> bool {
    FILES.iter().any(|name| dir.join(name).exists())
}

fn copy_data(from: &Path, to: &Path) -> Result<()> {
    for name in FILES.iter().filter(|name| from.join(name).exists()) {
        fs::copy(from.join(name), to.join(name))
            .with_context(|| format!("could not copy {name} to {}", to.display()))?;
    }
    Ok(())
}

/// Names the file that holds a folder chosen in Settings.
const LOCATION: &str = "data-location.txt";

fn location_files() -> impl Iterator<Item = PathBuf> {
    app_dir().into_iter().chain([personal_dir()]).map(|dir| dir.join(LOCATION))
}

static DATA_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);

/// The "data" folder next to the program, or the personal folder when the
/// program is somewhere read-only.
pub fn default_data_dir() -> PathBuf {
    app_dir()
        .map(|dir| dir.join("data"))
        .filter(|dir| prepare(dir).is_ok())
        .unwrap_or_else(personal_dir)
}

pub fn data_dir() -> PathBuf {
    if let Some(dir) = &*DATA_DIR.read().unwrap() {
        return dir.clone();
    }
    let dir = find_data_dir();
    DATA_DIR.write().unwrap().insert(dir).clone()
}

#[cfg(test)]
pub fn use_data_dir(dir: &Path) {
    *DATA_DIR.write().unwrap() = Some(dir.to_path_buf());
}

fn find_data_dir() -> PathBuf {
    // Lets a test keep its data elsewhere.
    if let Some(dir) = std::env::var_os("FURIGANA_OVERLAY_DATA") {
        return dir.into();
    }
    let chosen = location_files().find_map(|file| fs::read_to_string(file).ok());
    if let Some(dir) = chosen.map(|text| PathBuf::from(text.trim()))
        && dir.is_absolute()
    {
        return dir;
    }
    let dir = default_data_dir();
    let old = personal_dir();
    if dir != old && !has_data(&dir) && has_data(&old)
        && let Err(problem) = copy_data(&old, &dir)
    {
        eprintln!("{problem:#}");
    }
    dir
}

/// Keeps data in another folder from now on. A folder that already holds data
/// is used as it is; otherwise the current data is copied there. Returns
/// whether the folder already held data.
pub fn move_data(to: &Path) -> Result<bool> {
    if !to.is_absolute() {
        bail!("enter the full path of a folder");
    }
    prepare(to)?;
    let from = data_dir();
    let had_data = has_data(to);
    if !had_data {
        copy_data(&from, to)?;
    }
    for file in location_files() {
        let _ = fs::remove_file(file);
    }
    if to != default_data_dir() {
        let text = to.to_str().context("the folder name has characters that can't be stored")?;
        let saved = location_files().any(|file| {
            file.parent().is_some_and(|dir| fs::create_dir_all(dir).is_ok()) && fs::write(&file, text).is_ok()
        });
        if !saved {
            bail!("the new location could not be remembered");
        }
    }
    *DATA_DIR.write().unwrap() = Some(to.to_path_buf());
    Ok(had_data)
}

/// Where Anki decks are written: "export" next to the program if possible.
pub fn export_dir() -> PathBuf {
    let beside = if std::env::var_os("FURIGANA_OVERLAY_DATA").is_some() { None } else { app_dir() };
    beside
        .map(|dir| dir.join("export"))
        .filter(|dir| prepare(dir).is_ok())
        .unwrap_or_else(|| data_dir().join("export"))
}

pub fn load<T: Default + for<'a> Deserialize<'a>>(name: &str) -> T {
    let path = data_dir().join(name);
    let Ok(text) = fs::read_to_string(&path) else { return T::default() };
    serde_json::from_str(&text).unwrap_or_else(|_| {
        // Keep an unreadable file for the person instead of overwriting it.
        let _ = fs::rename(&path, path.with_extension("damaged.json"));
        T::default()
    })
}

/// Writes what `value` returns. It is asked only when it is this call's turn,
/// so that an older state never overwrites a newer one.
pub fn save<T: Serialize>(name: &str, value: impl FnOnce() -> T) -> Result<()> {
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let value = value();
    let dir = data_dir();
    fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
    let path = dir.join(name);
    // Write to a second file first so a crash cannot leave half a file.
    let partial = dir.join(format!("{name}.part"));
    fs::write(&partial, serde_json::to_string_pretty(&value)?)?;
    fs::rename(&partial, &path).with_context(|| format!("could not write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(lemma: &str, sentence: &str) -> Entry {
        Entry { lemma: lemma.into(), reading: "よみ".into(), sentence: sentence.into(), ..Default::default() }
    }

    #[test]
    fn counts_a_word_once_per_sentence() {
        let mut session = Session::new();
        for sentence in ["一", "一", "二"] {
            session.record(seen("勇者", sentence));
        }
        assert_eq!(session.entries.len(), 1);
        assert_eq!(session.entries[0].times_seen, 2);
        session.remove(&seen("勇者", "").key());
        session.record(seen("勇者", "三"));
        assert!(session.entries.is_empty());
    }

    #[test]
    fn clearing_leaves_known_words() {
        let mut session = Session::new();
        session.record(seen("勇者", "一"));
        session.record(seen("魔王", "二"));
        let mut known = Known::default();
        known.words.insert(word_key("勇者", "よみ"));
        session.clear(&known);
        assert_eq!(session.entries.iter().map(|e| e.lemma.as_str()).collect::<Vec<_>>(), ["勇者"]);
    }

    #[test]
    fn takes_over_the_old_background_switch() {
        let old = |json: &str| Settings::checked(serde_json::from_str(json).unwrap());
        assert_eq!(old(r#"{"size":0.6,"patch":false}"#).opacity, 0.0);
        assert_eq!(old(r#"{"size":0.6,"patch":true}"#), Settings { size: 0.6, ..Settings::default() });
        let old_languages = old(r#"{"english":true,"korean":false,"vietnamese":true}"#).languages;
        assert_eq!(old_languages, Languages { korean: false, ..Languages::default() });
        let saved = Settings { opacity: 0.4, text_colour: Some([1, 2, 3]), ..Settings::default() };
        assert_eq!(old(&serde_json::to_string(&saved).unwrap()), saved);
    }

    #[test]
    fn keeps_the_latest_word_last() {
        let mut session = Session::new();
        for (word, sentence) in [("勇者", "一"), ("魔王", "二"), ("勇者", "一")] {
            session.record(seen(word, sentence));
        }
        let order: Vec<&str> = session.entries.iter().map(|e| e.lemma.as_str()).collect();
        assert_eq!(order, ["魔王", "勇者"]);
        assert_eq!(session.entries[1].times_seen, 1);
    }

    #[test]
    fn copies_data_only_into_an_empty_folder() {
        let base = std::env::temp_dir().join(format!("furigana-store-{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        prepare(&a).unwrap();
        prepare(&b).unwrap();
        assert!(!has_data(&a));
        fs::write(a.join("known.json"), "{}").unwrap();
        copy_data(&a, &b).unwrap();
        assert!(has_data(&b) && !b.join("session.json").exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn known_kanji_cover_words_made_only_of_them() {
        let mut known = Known::default();
        known.kanji.extend(['日', '本']);
        assert!(known.covers("日本", "にほん"));
        assert!(!known.covers("日本語", "にほんご"));
        known.words.insert(word_key("日本語", "にほんご"));
        assert!(known.covers("日本語", "にほんご"));
        assert!(!known.covers("ひらがな", "ひらがな"));
    }

    #[test]
    fn reads_known_words_of_another_copy() {
        let base = std::env::temp_dir().join(format!("furigana-import-{}", std::process::id()));
        let data = base.join("data");
        prepare(&data).unwrap();
        let mut known = Known::default();
        known.words.insert(word_key("勇者", "ゆうしゃ"));
        known.kanji.insert('日');
        write_known(&data.join(KNOWN), &known).unwrap();
        // The file, its folder, or the folder of the program will do.
        for path in [data.join(KNOWN), data.clone(), base.clone()] {
            let read = read_known(&path).unwrap();
            assert_eq!((read.words, read.kanji), (known.words.clone(), known.kanji.clone()));
        }
        fs::write(data.join("settings.json"), r#"{"size":0.5}"#).unwrap();
        assert!(read_known(&data.join("settings.json")).is_err());
        fs::write(data.join(KNOWN), r#"{"words":["勇者\tゆうしゃ","broken"],"kanji":["日","x"]}"#).unwrap();
        let read = read_known(&base).unwrap();
        assert_eq!((read.words.len(), read.kanji.len()), (1, 1));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn formats_dates() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(1_798_361_412), "2026-12-27");
    }
}

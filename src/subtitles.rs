//! Reads the subtitles of a film ahead of time: finds them next to the film or
//! inside it, works out every reading, and recognises where playback is from
//! the lines that show up on screen.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::dict::Dictionary;
use crate::text::{Analyser, WordInText, has_kanji};

/// One subtitle, with times in seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub lines: Vec<String>,
}

impl Cue {
    pub fn text(&self) -> String {
        self.lines.concat()
    }
}

/// Every subtitle of a film, in order, with the readings already worked out.
#[derive(Default)]
pub struct Library {
    pub cues: Vec<Cue>,
    pub readings: HashMap<String, Vec<WordInText>>,
}

const SUBTITLE_FILES: [&str; 4] = ["srt", "ass", "ssa", "vtt"];
const FILM_FILES: [&str; 14] =
    ["mkv", "mp4", "m4v", "webm", "avi", "mov", "ts", "m2ts", "wmv", "flv", "ogm", "mpg", "mpeg", "mka"];

fn has_type(path: &Path, types: &[&str]) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| types.contains(&e.to_lowercase().as_str()))
}

pub fn is_subtitle(path: &Path) -> bool {
    has_type(path, &SUBTITLE_FILES)
}

pub fn is_film(path: &Path) -> bool {
    has_type(path, &FILM_FILES)
}

/// Whether text is Japanese, rather than Chinese or another language.
fn is_japanese(cues: &[Cue]) -> bool {
    let kana = |c: &Cue| c.lines.iter().any(|l| l.chars().any(|c| ('ぁ'..='ヺ').contains(&c)));
    cues.iter().filter(|c| kana(c)).count() * 3 > cues.len()
}

/// Loads the Japanese subtitles for a film or from a subtitle file. `progress`
/// gets a share from 0 to 1 and returns false to give up. `None` means that
/// there are none.
pub fn load(
    path: &Path,
    analyser: &Analyser,
    mut progress: impl FnMut(f32) -> bool,
) -> Result<Option<(Library, String)>> {
    // Finding the text is slow only when a large film has to be searched.
    let found = if is_subtitle(path) {
        Some((parse_file(path)?, path.to_path_buf()))
    } else {
        beside(path)
            .into_iter()
            .filter_map(|file| Some((parse_file(&file).ok()?, file)))
            .find(|(cues, _)| is_japanese(cues))
    };
    let (mut cues, name) = match found {
        Some((cues, file)) => (cues, file),
        None if has_type(path, &["mkv", "webm", "mka"]) => {
            let tracks = matroska(path, |share| progress(share * 0.6))?;
            let Some(cues) = tracks.into_iter().filter(|cues| is_japanese(cues)).max_by_key(Vec::len) else {
                return Ok(None);
            };
            (cues, path.to_path_buf())
        }
        None => return Ok(None),
    };
    cues.retain(|c| !c.lines.is_empty());
    cues.sort_by(|a, b| a.start.total_cmp(&b.start));
    if cues.is_empty() {
        return Ok(None);
    }
    let mut dictionary = Dictionary::default();
    let mut readings = HashMap::new();
    for (i, cue) in cues.iter().enumerate() {
        let text = cue.text();
        if has_kanji(&text) && !readings.contains_key(&text) {
            let words = analyser.words(&text, &mut dictionary);
            readings.insert(text, words);
        }
        if i.is_multiple_of(16) && !progress(0.6 + 0.4 * i as f32 / cues.len() as f32) {
            bail!("stopped");
        }
    }
    progress(1.0);
    let name = name.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(Some((Library { cues, readings }, name)))
}

/// Subtitle files that belong to a film, the likeliest first.
fn beside(film: &Path) -> Vec<PathBuf> {
    let Some(stem) = film.file_stem().map(|s| s.to_string_lossy().to_lowercase()) else { return Vec::new() };
    let folder = film.parent().unwrap_or(Path::new("."));
    let mut found: Vec<(u8, PathBuf)> = Vec::new();
    for (rank, folder) in [folder.to_path_buf()]
        .into_iter()
        .chain(["Subs", "subs", "Subtitles", "subtitles", "字幕"].map(|name| folder.join(name)))
        .enumerate()
    {
        let Ok(files) = std::fs::read_dir(folder) else { continue };
        for path in files.filter_map(|f| Some(f.ok()?.path())).filter(|p| is_subtitle(p)) {
            let Some(name) = path.file_stem().map(|s| s.to_string_lossy().to_lowercase()) else { continue };
            let Some(rest) = name.strip_prefix(&stem) else { continue };
            // "Film 1" must not take the subtitles of "Film 10".
            if rest.starts_with(|c: char| c.is_alphanumeric()) {
                continue;
            }
            let japanese = ["ja", "jp", "jpn", "japanese", "日本語"]
                .iter()
                .any(|tag| rest.split(|c: char| !c.is_alphanumeric()).any(|part| part == *tag));
            let rank = if japanese { 0 } else { 2 } + u8::from(rank > 0);
            if !found.iter().any(|(_, p)| *p == path) {
                found.push((rank, path));
            }
        }
    }
    found.sort();
    found.into_iter().map(|(_, path)| path).collect()
}

fn parse_file(path: &Path) -> Result<Vec<Cue>> {
    const LARGEST: u64 = 32 << 20;
    let file = File::open(path).with_context(|| format!("could not open {}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(LARGEST).read_to_end(&mut bytes)?;
    Ok(parse(&decode(&bytes)))
}

/// Japanese subtitle files come in several encodings and rarely say which.
fn decode(bytes: &[u8]) -> String {
    if let Some((encoding, _)) = encoding_rs::Encoding::for_bom(bytes) {
        return encoding.decode(bytes).0.into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    for encoding in [encoding_rs::SHIFT_JIS, encoding_rs::EUC_JP] {
        let (text, _, errors) = encoding.decode(bytes);
        if !errors {
            return text.into_owned();
        }
    }
    encoding_rs::SHIFT_JIS.decode(bytes).0.into_owned()
}

/// Reads SRT, WebVTT, ASS and SSA text.
pub fn parse(text: &str) -> Vec<Cue> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = if text.contains("[Events]") { parse_ass(&text) } else { parse_srt(&text) };
    cues.retain(|c| !c.lines.is_empty());
    cues
}

fn parse_srt(text: &str) -> Vec<Cue> {
    let mut cues: Vec<Cue> = Vec::new();
    let mut open = false;
    for line in text.lines() {
        if let Some((start, end)) = line.split_once("-->")
            && let (Some(start), Some(end)) = (time(start), time(end.split_whitespace().next().unwrap_or("")))
        {
            cues.push(Cue { start, end, lines: Vec::new() });
            open = true;
        } else if line.trim().is_empty() {
            open = false;
        } else if open && let Some(cue) = cues.last_mut() {
            let line = clean(line, '<', '>');
            if !line.is_empty() {
                cue.lines.push(line);
            }
        }
    }
    cues
}

fn parse_ass(text: &str) -> Vec<Cue> {
    let mut order: Vec<String> = Vec::new();
    let mut cues = Vec::new();
    let mut events = false;
    for line in text.lines() {
        if line.starts_with('[') {
            events = line.trim() == "[Events]";
        } else if events && let Some(names) = line.strip_prefix("Format:") {
            order = names.split(',').map(|n| n.trim().to_lowercase()).collect();
        } else if events && let Some(fields) = line.strip_prefix("Dialogue:") {
            let fields: Vec<&str> = fields.trim_start().splitn(order.len().max(1), ',').collect();
            let field = |name: &str| order.iter().position(|n| n == name).and_then(|i| fields.get(i)).copied();
            let (Some(start), Some(end), Some(text)) =
                (field("start").and_then(time), field("end").and_then(time), field("text"))
            else {
                continue;
            };
            cues.push(Cue { start, end, lines: ass_lines(text) });
        }
    }
    cues
}

fn ass_lines(text: &str) -> Vec<String> {
    // "\p1" switches to drawing shapes with numbers.
    if text.contains("\\p1") || text.contains("\\p2") || text.contains("\\p4") {
        return Vec::new();
    }
    let text = text.replace("\\N", "\n").replace("\\n", "\n").replace("\\h", " ");
    text.lines().map(|l| clean(l, '{', '}')).filter(|l| !l.is_empty()).collect()
}

/// Removes tags such as <i> or {\an8}, and the usual escapes.
fn clean(line: &str, open: char, close: char) -> String {
    let mut inside = false;
    let kept: String = line
        .chars()
        .filter(|&c| {
            let was = inside;
            if c == open {
                inside = true;
            } else if c == close {
                inside = false;
            }
            !(was || inside)
        })
        .collect();
    let kept = kept.replace("&lt;", "<").replace("&gt;", ">").replace("&nbsp;", " ").replace("&amp;", "&");
    let kept = if open == '<' { clean_ass_in_srt(&kept) } else { kept };
    kept.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{feff}')).to_string()
}

fn clean_ass_in_srt(line: &str) -> String {
    if line.contains("{\\") { clean(line, '{', '}') } else { line.to_string() }
}

/// Seconds in "01:02:03,450", "02:03.450" or "1:02:03.45".
fn time(text: &str) -> Option<f64> {
    let text = text.trim().replace(',', ".");
    let mut seconds = 0.0;
    for part in text.split(':') {
        seconds = seconds * 60.0 + part.trim().parse::<f64>().ok()?;
    }
    text.contains(':').then_some(seconds)
}

// Matroska films hold their subtitles inside. Only the headers of blocks are
// read; pictures and sound are skipped.

/// How the text of a subtitle track is stored.
#[derive(Clone, Default)]
struct TextTrack {
    number: u64,
    kind: u64,
    codec: String,
    language: String,
    zlib: bool,
    /// Bytes that were cut from the start of every block.
    prefix: Vec<u8>,
    cues: Vec<Cue>,
}

struct Element {
    id: u32,
    /// Where the content ends; the end of the parent if the size is unknown.
    end: u64,
}

struct Matroska<R> {
    input: BufReader<R>,
    position: u64,
}

impl<R: Read + Seek> Matroska<R> {
    fn bytes(&mut self, count: usize) -> Result<Vec<u8>> {
        let mut bytes = vec![0; count];
        self.input.read_exact(&mut bytes)?;
        self.position += count as u64;
        Ok(bytes)
    }

    fn jump(&mut self, to: u64) -> Result<()> {
        // Staying inside the buffer avoids reading the same bytes again.
        self.input.seek_relative(to as i64 - self.position as i64)?;
        self.position = to;
        Ok(())
    }

    /// A number whose first byte tells its length. `None` if all bits are set.
    fn number(&mut self, keep_marker: bool) -> Result<Option<u64>> {
        let first = self.bytes(1)?[0];
        let length = first.leading_zeros() as usize + 1;
        if length > 8 {
            bail!("the film file is damaged");
        }
        let marker = 0x80u8 >> (length - 1);
        let mut value = u64::from(if keep_marker { first } else { first & !marker });
        for b in self.bytes(length - 1)? {
            value = value << 8 | u64::from(b);
        }
        let unknown = !keep_marker && value == (1u64 << (7 * length)) - 1;
        Ok((!unknown).then_some(value))
    }

    fn element(&mut self, parent_end: u64) -> Result<Option<Element>> {
        if self.position + 2 > parent_end {
            return Ok(None);
        }
        let id = self.number(true)?.context("the film file is damaged")? as u32;
        let size = self.number(false)?;
        let end = size.map_or(parent_end, |s| self.position.saturating_add(s)).min(parent_end);
        Ok(Some(Element { id, end }))
    }

    fn unsigned(&mut self, end: u64) -> Result<u64> {
        let length = (end - self.position).min(8) as usize;
        Ok(self.bytes(length)?.into_iter().fold(0, |value, b| value << 8 | u64::from(b)))
    }

    /// The content of a small element.
    fn content(&mut self, end: u64) -> Result<Vec<u8>> {
        let length = end - self.position;
        if length > 1 << 20 {
            bail!("the film file is damaged");
        }
        self.bytes(length as usize)
    }
}

const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const CLUSTER: u32 = 0x1F43_B675;
const CLUSTER_TIME: u32 = 0xE7;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_DURATION: u32 = 0x9B;

/// The text subtitle tracks inside a Matroska film.
fn matroska(path: &Path, mut progress: impl FnMut(f32) -> bool) -> Result<Vec<Vec<Cue>>> {
    let file = File::open(path)?;
    let length = file.metadata()?.len();
    let mut film = Matroska { input: BufReader::with_capacity(1 << 16, file), position: 0 };
    let mut tracks: Vec<TextTrack> = Vec::new();
    let mut scale = 1_000_000;
    let mut cluster_time = 0;
    let mut steps = 0u32;
    while let Ok(Some(element)) = film.element(length) {
        steps += 1;
        if steps.is_multiple_of(256) && !progress(film.position as f32 / length as f32) {
            bail!("stopped");
        }
        match element.id {
            // Go into these; what they hold comes next.
            SEGMENT | INFO | CLUSTER => continue,
            TIMESTAMP_SCALE => scale = film.unsigned(element.end)?.max(1),
            TRACKS => {
                while let Some(entry) = film.element(element.end)? {
                    if entry.id == TRACK_ENTRY {
                        let track = track(&mut film, entry.end)?;
                        if track.kind == 0x11 && track.codec.starts_with("S_TEXT/") {
                            tracks.push(track);
                        }
                    }
                    film.jump(entry.end)?;
                }
                if tracks.is_empty() {
                    return Ok(Vec::new());
                }
                // A track marked as Japanese makes the others unnecessary.
                if tracks.iter().any(|t| t.language.starts_with("ja") || t.language == "jpn") {
                    tracks.retain(|t| t.language.starts_with("ja") || t.language == "jpn");
                }
            }
            CLUSTER_TIME => cluster_time = film.unsigned(element.end)?,
            SIMPLE_BLOCK => {
                block(&mut film, element.end, &mut tracks, cluster_time, scale)?;
            }
            BLOCK_GROUP => {
                let mut added = None;
                while let Some(part) = film.element(element.end)? {
                    match part.id {
                        BLOCK => added = block(&mut film, part.end, &mut tracks, cluster_time, scale)?,
                        BLOCK_DURATION => {
                            let duration = film.unsigned(part.end)?;
                            if let Some(cue) = added.and_then(|i: usize| tracks[i].cues.last_mut()) {
                                cue.end = cue.start + (duration * scale) as f64 / 1e9;
                            }
                        }
                        _ => {}
                    }
                    film.jump(part.end)?;
                }
            }
            _ => {}
        }
        film.jump(element.end)?;
    }
    Ok(tracks.into_iter().map(|t| t.cues).collect())
}

fn track<R: Read + Seek>(film: &mut Matroska<R>, end: u64) -> Result<TextTrack> {
    let mut track = TextTrack { language: "eng".into(), ..Default::default() };
    // Containers inside a track entry that say how blocks are compressed.
    const CONTAINERS: [u32; 3] = [0x6D80, 0x6240, 0x5034];
    let mut compressed = false;
    let mut method = 0;
    while let Some(part) = film.element(end)? {
        match part.id {
            id if CONTAINERS.contains(&id) => {
                compressed |= id == 0x5034;
                continue;
            }
            0xD7 => track.number = film.unsigned(part.end)?,
            0x83 => track.kind = film.unsigned(part.end)?,
            0x86 => track.codec = String::from_utf8_lossy(&film.content(part.end)?).into_owned(),
            0x22_B59C | 0x22_B59D => {
                let language = film.content(part.end)?;
                track.language = String::from_utf8_lossy(&language).trim_end_matches('\0').to_string();
            }
            0x4254 => method = film.unsigned(part.end)?,
            0x4255 => track.prefix = film.content(part.end)?,
            _ => {}
        }
        film.jump(part.end)?;
    }
    track.zlib = compressed && method == 0;
    Ok(track)
}

/// Reads a block if it belongs to one of the tracks, and says to which.
fn block<R: Read + Seek>(
    film: &mut Matroska<R>,
    end: u64,
    tracks: &mut [TextTrack],
    cluster_time: u64,
    scale: u64,
) -> Result<Option<usize>> {
    let number = film.number(false)?.unwrap_or(0);
    let Some(i) = tracks.iter().position(|t| t.number == number) else { return Ok(None) };
    let head = film.bytes(3)?;
    let relative = i16::from_be_bytes([head[0], head[1]]);
    let mut data = film.content(end)?;
    let track = &mut tracks[i];
    if track.zlib {
        let mut plain = Vec::new();
        flate2::read::ZlibDecoder::new(&data[..]).take(1 << 20).read_to_end(&mut plain)?;
        data = plain;
    } else if !track.prefix.is_empty() {
        data = [track.prefix.as_slice(), &data].concat();
    }
    let text = String::from_utf8_lossy(&data);
    let lines = if track.codec.ends_with("ASS") || track.codec.ends_with("SSA") {
        // ReadOrder, Layer, Style, Name, three margins and Effect come first.
        ass_lines(text.splitn(9, ',').nth(8).unwrap_or(""))
    } else {
        text.lines().map(|l| clean(l, '<', '>')).filter(|l| !l.is_empty()).collect()
    };
    let start = (cluster_time as i64 + i64::from(relative)).max(0) as f64 * scale as f64 / 1e9;
    track.cues.push(Cue { start, end: start + 5.0, lines });
    Ok(Some(i))
}

/// The film that a player has open.
pub fn playing(process: Option<u32>, title: &str) -> Option<PathBuf> {
    let mut films: Vec<PathBuf> = Vec::new();
    if let Some(process) = process {
        films.extend(open_files(process));
    }
    if title.contains("VLC") {
        films.extend(vlc_recent());
    }
    films.retain(|p| is_film(p) && p.exists());
    // Most players show the name of the file in their title.
    let named = films.iter().position(|p| p.file_stem().is_some_and(|s| title.contains(&*s.to_string_lossy())));
    let first = named.unwrap_or(0);
    (first < films.len()).then(|| films.swap_remove(first))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_files(process: u32) -> Vec<PathBuf> {
    let Ok(files) = std::fs::read_dir(format!("/proc/{process}/fd")) else { return Vec::new() };
    files.filter_map(|f| std::fs::read_link(f.ok()?.path()).ok()).collect()
}

#[cfg(target_os = "macos")]
fn open_files(process: u32) -> Vec<PathBuf> {
    let list = std::process::Command::new("lsof").args(["-n", "-P", "-Fn", "-p", &process.to_string()]).output();
    let Ok(list) = list else { return Vec::new() };
    String::from_utf8_lossy(&list.stdout).lines().filter_map(|l| l.strip_prefix("n/")).map(|l| format!("/{l}").into()).collect()
}

/// Windows does not say which files a program has open, but the film a player
/// was started with is in its command line.
#[cfg(windows)]
fn open_files(process: u32) -> Vec<PathBuf> {
    let Some(line) = crate::plain::command_line(process) else { return Vec::new() };
    // Paths with spaces are quoted.
    line.split('"').enumerate().flat_map(|(i, part)| {
        if i % 2 == 1 { vec![part.to_string()] } else { part.split_whitespace().map(String::from).collect() }
    })
    .map(|part| film_address(&part).unwrap_or_else(|| part.into()))
    .collect()
}

/// The films VLC played last, newest first.
fn vlc_recent() -> Vec<PathBuf> {
    let Some(settings) = vlc_settings().and_then(|path| std::fs::read_to_string(path).ok()) else { return Vec::new() };
    recent_films(&settings)
}

fn vlc_settings() -> Option<PathBuf> {
    if cfg!(windows) {
        Some(PathBuf::from(std::env::var_os("APPDATA")?).join("vlc/vlc-qt-interface.ini"))
    } else {
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        let config = config.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
        Some(config.join("vlc/vlc-qt-interface.conf"))
    }
}

fn recent_films(settings: &str) -> Vec<PathBuf> {
    settings
        .lines()
        .skip_while(|l| l.trim() != "[RecentsMRL]")
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .find_map(|l| l.strip_prefix("list="))
        .map(|list| list.split(", ").filter_map(|a| film_address(a.trim().trim_matches('"'))).collect())
        .unwrap_or_default()
}

/// The path in an address such as file:///C:/Films/My%20film.mkv.
fn film_address(address: &str) -> Option<PathBuf> {
    let path = address.strip_prefix("file://")?.as_bytes();
    let mut bytes = Vec::new();
    let mut i = 0;
    while i < path.len() {
        let code = path.get(i + 1..i + 3).and_then(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok());
        match code.filter(|_| path[i] == b'%') {
            Some(byte) => {
                bytes.push(byte);
                i += 3;
            }
            None => {
                bytes.push(path[i]);
                i += 1;
            }
        }
    }
    let path = String::from_utf8(bytes).ok()?;
    // Windows paths have a slash too many: /C:/Films.
    let drive = path.as_bytes().get(2) == Some(&b':');
    Some(if drive { path[1..].into() } else { path.into() })
}

/// A subtitle line that text on screen was recognised as.
#[derive(Debug, PartialEq)]
pub struct Recognised {
    pub cue: usize,
    /// The exact text, and for each character the one that was read for it.
    pub text: Vec<(char, Option<usize>)>,
}

/// Follows playback by comparing what is on screen with the subtitles.
pub struct Timeline {
    pub library: std::sync::Arc<Library>,
    /// Seconds between the clock used here and the time in the film.
    offset: Option<f64>,
    last: Option<usize>,
}

impl Timeline {
    pub fn new(library: std::sync::Arc<Library>) -> Timeline {
        Timeline { library, offset: None, last: None }
    }

    /// Notes that a subtitle appeared at `now`, in seconds.
    pub fn seen(&mut self, cue: usize, now: f64) {
        self.offset = Some(now - self.library.cues[cue].start);
        self.last = Some(cue);
    }

    /// The subtitles most likely to appear at `now`, best first. Pausing only
    /// delays the next one, so that is always among them.
    pub fn expected(&self, now: f64) -> Vec<usize> {
        let (Some(offset), Some(last)) = (self.offset, self.last) else { return Vec::new() };
        let cues = &self.library.cues;
        let late = |i: usize| (cues[i].start - (now - offset)).abs();
        let mut likely: Vec<usize> = (0..cues.len()).filter(|&i| late(i) < 0.7 || i == last + 1).collect();
        likely.sort_by(|&a, &b| late(a).total_cmp(&late(b)));
        likely
    }

    /// Finds the subtitle line that was read as `read`, with some mistakes.
    pub fn recognise(&self, read: &[char], now: f64) -> Option<Recognised> {
        let expected = self.expected(now);
        let mut best: Option<(f32, Recognised)> = None;
        for (i, cue) in self.library.cues.iter().enumerate() {
            let likely = expected.contains(&i);
            if read.len() < 3 && !likely {
                continue;
            }
            for line in &cue.lines {
                let line: Vec<char> = line.chars().collect();
                if read.iter().filter(|c| line.contains(c)).count() * 5 < read.len() * 2 {
                    continue;
                }
                let (cost, text) = compare(read, &line);
                let cost = cost as f32 / read.len() as f32
                    + 0.1 * (line.len() - text.len()) as f32 / line.len() as f32
                    - if likely { 0.08 } else { 0.0 };
                if cost < 0.4 && best.as_ref().is_none_or(|b| cost < b.0) {
                    best = Some((cost, Recognised { cue: i, text }));
                }
            }
        }
        best.map(|(_, recognised)| recognised)
    }
}

/// Aligns text that was read with the part of `line` it fits best, because
/// players break long lines in two. Returns the number of mistakes, and that
/// part with the position in `read` of each character.
fn compare(read: &[char], line: &[char]) -> (usize, Vec<(char, Option<usize>)>) {
    let (n, m) = (read.len(), line.len());
    // cost[i][j]: the first i characters read against some part ending at j.
    let mut cost = vec![vec![0usize; m + 1]; n + 1];
    for i in 1..=n {
        cost[i][0] = i;
        for j in 1..=m {
            let swap = cost[i - 1][j - 1] + usize::from(read[i - 1] != line[j - 1]);
            cost[i][j] = swap.min(cost[i - 1][j] + 1).min(cost[i][j - 1] + 1);
        }
    }
    let mut end = (0..=m).rev().min_by_key(|&j| cost[n][j]).unwrap_or(m);
    let mistakes = cost[n][end];
    let (mut i, mut j) = (n, end);
    let mut text = Vec::new();
    while i > 0 && j > 0 {
        if cost[i][j] == cost[i - 1][j - 1] + usize::from(read[i - 1] != line[j - 1]) {
            text.push((line[j - 1], Some(i - 1)));
            (i, j) = (i - 1, j - 1);
        } else if cost[i][j] == cost[i - 1][j] + 1 {
            i -= 1;
        } else {
            text.push((line[j - 1], None));
            j -= 1;
        }
    }
    // Characters missed at the ends belong to the line as well.
    if j <= 2 {
        while j > 0 {
            text.push((line[j - 1], None));
            j -= 1;
        }
    }
    text.reverse();
    if m - end <= 2 {
        while end < m {
            text.push((line[end], None));
            end += 1;
        }
    }
    (mistakes, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(start: f64, end: f64, lines: &[&str]) -> Cue {
        Cue { start, end, lines: lines.iter().map(|l| l.to_string()).collect() }
    }

    #[test]
    fn reads_every_text_format() {
        let srt = "1\r\n00:00:01,500 --> 00:00:03,000\r\n<i>行くぞ！</i>\r\n{\\an8}急げ\r\n\r\n2\r\n01:00:00,000 --> 01:00:01,000\r\nはい\r\n";
        assert_eq!(parse(srt), [cue(1.5, 3.0, &["行くぞ！", "急げ"]), cue(3600.0, 3601.0, &["はい"])]);
        let vtt = "WEBVTT\n\nNOTE x\n\n00:01.000 --> 00:02.000 line:0\n待って&amp;\n";
        assert_eq!(parse(vtt), [cue(1.0, 2.0, &["待って&"])]);
        let ass = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:02.50,Default,,0,0,0,,{\\fad(1,1)}ねえ,聞いて\\Nいるの\nDialogue: 0,0:00:01.00,0:00:02.50,Default,,0,0,0,,{\\p1}m 0 0 l 5 5\n";
        assert_eq!(parse(ass), [cue(1.0, 2.5, &["ねえ,聞いて", "いるの"])]);
    }

    #[test]
    fn reads_old_encodings() {
        for encoding in [encoding_rs::SHIFT_JIS, encoding_rs::EUC_JP] {
            let bytes = encoding.encode("危険な森を通らなければならない。準備は終わった").0;
            assert!(decode(&bytes).starts_with("危険な森"), "{}", encoding.name());
        }
    }

    #[test]
    fn finds_what_vlc_played() {
        let settings = "[MainWindow]\nx=1\n[RecentsMRL]\nlist=file:///C:/Films/My%20film.mkv, file:///home/a/%E6%98%A0%E7%94%BB.mp4\ntimes=-1, 5\n";
        assert_eq!(recent_films(settings), [PathBuf::from("C:/Films/My film.mkv"), "/home/a/映画.mp4".into()]);
    }

    #[test]
    fn recognises_misread_and_broken_lines() {
        let cues = vec![
            cue(1.0, 2.0, &["危険な森を通らなければならない。", "準備はもう終わっている。"]),
            cue(5.0, 6.0, &["急げ！敵が門の前まで来ている！"]),
            cue(9.0, 10.0, &["はい"]),
        ];
        let mut timeline = Timeline::new(std::sync::Arc::new(Library { cues, readings: HashMap::new() }));
        let read = |t: &Timeline, text: &str, now: f64| {
            let text: Vec<char> = text.chars().collect();
            t.recognise(&text, now).map(|r| (r.cue, r.text.iter().map(|c| c.0).collect::<String>()))
        };
        assert_eq!(read(&timeline, "急け敵が門の前まて来ている", 0.0), Some((1, "急げ！敵が門の前まで来ている！".into())));
        assert_eq!(read(&timeline, "森を通らなけれ", 0.0).unwrap().0, 0);
        assert_eq!(read(&timeline, "全然違う文章です", 0.0), None);
        assert_eq!(read(&timeline, "はい", 0.0), None);
        // Once playback is known, the time tells which one comes next.
        timeline.seen(1, 105.0);
        assert_eq!(timeline.expected(109.1), [2]);
        assert_eq!(read(&timeline, "はい", 109.1), Some((2, "はい".into())));
    }
}

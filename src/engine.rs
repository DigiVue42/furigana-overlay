//! The background worker: watches one window, reads new text and publishes
//! where furigana belongs.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

mod ahead;
mod video;

use anyhow::{Context, Result};
use image::{ImageDecoder, ImageReader, RgbImage, imageops};

use crate::anki;
use crate::capture::{Bounds, Desktop, Placement, WindowInfo};
use crate::colour::{self, Style};
use crate::dict::Dictionary;
use crate::ocr::{self, Line, Ocr, Rect};
use crate::store::{self, Entry, Known, Session, Settings};
use crate::subtitles::Timeline;
use crate::text::{Analyser, WordInText, sentence};
use ahead::Ahead;
pub use ahead::{ReadAhead, Stage};
use video::{Over, Video};

/// Furigana for one group of kanji, in pixels of the captured image.
#[derive(Clone, Debug)]
pub struct Mark {
    /// The kanji the furigana belongs to.
    pub kanji: Rect,
    /// Free space where the furigana go: above the kanji, or to the right of
    /// them in vertical text, unless `other_side` is set.
    pub room: f32,
    pub vertical: bool,
    pub kana: String,
    pub style: Style,
    pub lemma: String,
    pub reading: String,
    /// Goes on the other side, under the text (or to the left of a column),
    /// because something else is close above it.
    pub other_side: bool,
    /// What the kanji looked like when they were read.
    look: Vec<u8>,
    /// Over a moving picture, the line whose letters are followed instead.
    line: Option<usize>,
    /// Whether they still look like that.
    current: bool,
}

/// A sentence or paragraph on screen, with the words in it.
#[derive(Clone, Debug)]
pub struct Passage {
    pub text: String,
    pub words: Vec<WordInText>,
}

/// What the overlay draws.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub bounds: Bounds,
    /// Size of the captured image, which can differ from `bounds` on Retina screens.
    pub image: (u32, u32),
    pub cover: Option<Bounds>,
    pub marks: Vec<Mark>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Status {
    #[default]
    Starting,
    Idle,
    Watching,
    /// The window is read, but nothing can be drawn over it.
    Exclusive,
    Minimised,
    Closed,
    Failed(String),
}

pub struct State {
    /// Whether the overlay is switched on.
    pub enabled: bool,
    pub windows: Vec<WindowInfo>,
    pub target: Option<WindowInfo>,
    pub status: Status,
    /// Present only while the overlay should be on screen.
    pub frame: Option<Frame>,
    /// Time from the last change on screen to the first furigana for it.
    pub delay: Option<Duration>,
    /// The text on screen, for the phone.
    pub passages: Arc<Vec<Passage>>,
    picture: Option<Arc<RgbImage>>,
    picture_until: Option<Instant>,
    tools: Option<(Arc<Ocr>, Arc<Analyser>)>,
    pub read_ahead: ReadAhead,
    /// Subtitles, or a film, chosen by hand for this window.
    pub subtitle_file: Option<PathBuf>,
    pub session: Session,
    pub known: Known,
    pub settings: Settings,
}

impl State {
    pub fn load() -> State {
        let mut session: Session = store::load("session.json");
        if session.entries.is_empty() {
            session = Session::new();
        }
        State {
            enabled: true,
            windows: Vec::new(),
            target: None,
            status: Status::Starting,
            frame: None,
            delay: None,
            passages: Arc::default(),
            picture: None,
            picture_until: None,
            tools: None,
            read_ahead: ReadAhead::default(),
            subtitle_file: None,
            session,
            known: store::load("known.json"),
            settings: Settings::load(),
        }
    }
}

impl State {
    /// Words that are not known yet.
    pub fn learning(&self) -> Vec<Entry> {
        let known = |e: &&Entry| !self.known.covers(&e.lemma, &e.reading);
        self.session.entries.iter().filter(known).cloned().collect()
    }

    /// What is going on, and whether it deserves attention.
    pub fn summary(&self) -> (String, bool) {
        let text = match &self.status {
            Status::Starting => "Getting ready…",
            Status::Idle => "Furigana will appear over the window you choose.",
            _ if !self.enabled && self.target.is_some() => "Furigana is switched off.",
            Status::Watching => {
                let subtitles = match &self.read_ahead.stage {
                    Stage::Reading(_) => " Reading its subtitles ahead…",
                    Stage::Ready { .. } => " Its subtitles were read ahead.",
                    Stage::NoSubtitles(_) | Stage::Failed(_) => " No subtitles to read ahead, see Settings.",
                    Stage::Off | Stage::NoFilm => "",
                };
                return (format!("Reading this window.{subtitles}"), true);
            }
            Status::Exclusive => {
                let text = "This window uses exclusive full screen, which hides the furigana. Switch \"exclusive\" off in its settings.";
                return (text.into(), true);
            }
            Status::Minimised => "Paused while the window is minimised.",
            Status::Closed => "That window has closed. Choose another one.",
            Status::Failed(problem) => return (format!("The window can't be read: {problem}"), true),
        };
        (text.into(), false)
    }
}

/// A picture that did not come from the window, with its text.
pub struct Photo {
    pub image: RgbImage,
    pub frame: Frame,
    pub passages: Arc<Vec<Passage>>,
}

/// Longest side of a photo that is read.
const PHOTO: u32 = 2400;

/// Makes a picture smaller if its longest side is longer than this.
pub fn shrink(image: &RgbImage, longest: u32) -> RgbImage {
    let (w, h) = image.dimensions();
    if w.max(h) <= longest {
        return image.clone();
    }
    let share = longest as f32 / w.max(h) as f32;
    let side = |length: u32| ((length as f32 * share) as u32).max(1);
    imageops::thumbnail(image, side(w), side(h))
}

enum Command {
    ListWindows,
    Watch(Option<WindowInfo>),
    /// Look at the state again: the overlay was switched on or off.
    Wake,
}

impl Mark {
    /// A mark to show in Settings how furigana will look.
    pub fn sample(kanji: Rect, kana: &str, style: Style) -> Mark {
        Mark {
            kanji,
            room: kanji.h,
            vertical: false,
            kana: kana.into(),
            style,
            lemma: String::new(),
            reading: String::new(),
            other_side: false,
            look: Vec::new(),
            line: None,
            current: true,
        }
    }
}

/// Handle used by the interface, on the desktop and on the phone.
#[derive(Clone)]
pub struct Engine {
    state: Arc<Mutex<State>>,
    commands: Sender<Command>,
    changed: Changed,
}

/// Called whenever there is something new to draw.
type Changed = Arc<dyn Fn() + Send + Sync>;

impl Engine {
    /// `changed` is called whenever there is something new to draw.
    pub fn start(state: State, changed: impl Fn() + Send + Sync + 'static) -> Engine {
        let state = Arc::new(Mutex::new(state));
        let changed: Changed = Arc::new(changed);
        let (commands, receiver) = channel();
        let engine = Engine { state: state.clone(), commands, changed: changed.clone() };
        thread::spawn(move || match Worker::new(state.clone(), changed.clone()) {
            Ok(mut worker) => worker.run(&receiver),
            Err(problem) => {
                lock(&state).status = Status::Failed(format!("{problem:#}"));
                changed();
                eprintln!("could not start: {problem:#}");
            }
        });
        engine
    }

    /// Has everything drawn again.
    pub fn refresh(&self) {
        (self.changed)();
    }

    /// Changes which words and kanji are known, and remembers it.
    pub fn change_known(&self, change: impl FnOnce(&mut Known)) -> Result<()> {
        change(&mut self.state().known);
        (self.changed)();
        store::save("known.json", || self.state().known.clone())
    }

    pub fn change_settings(&self, settings: Settings) -> Result<()> {
        self.state().settings = settings;
        (self.changed)();
        store::save("settings.json", || self.state().settings.clone())
    }

    fn change_session(&self, change: impl FnOnce(&mut State)) -> Result<()> {
        change(&mut self.state());
        (self.changed)();
        store::save("session.json", || self.state().session.clone())
    }

    pub fn remove_word(&self, key: &str) -> Result<()> {
        self.change_session(|state| state.session.remove(key))
    }

    /// Empties the word log, except for known words.
    pub fn clear_log(&self) -> Result<()> {
        self.change_session(|state| state.session.clear(&state.known))
    }

    /// Adds words that were read from a photo.
    pub fn log_words(&self, words: Vec<Entry>) -> Result<()> {
        self.change_session(|state| words.into_iter().for_each(|entry| state.session.record(entry)))
    }

    /// Writes an Anki deck of the words that are not known. Returns the file
    /// and the number of cards.
    pub fn export(&self, dictionary: &mut Dictionary) -> Result<(PathBuf, usize)> {
        let (entries, settings) = {
            let state = self.state();
            (state.learning(), state.settings.clone())
        };
        Ok((anki::export_today(&entries, dictionary, &settings)?, entries.len()))
    }

    /// The latest picture of the window with its furigana, if there is one.
    /// Pictures are kept only for a few seconds after somebody asked.
    pub fn picture(&self) -> Option<(Arc<RgbImage>, Frame)> {
        let mut state = self.state();
        state.picture_until = Some(Instant::now() + Duration::from_secs(4));
        Some((state.picture.clone()?, state.frame.clone()?))
    }

    /// Reads the text in a photo or a screenshot, given as a file's content,
    /// and logs its words.
    pub fn read_photo(&self, file: &[u8]) -> Result<Photo> {
        let mut reader = ImageReader::new(std::io::Cursor::new(file)).with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(12_000);
        limits.max_image_height = Some(12_000);
        limits.max_alloc = Some(256 << 20);
        reader.limits(limits);
        let mut decoder = reader.into_decoder().context("this kind of picture is not supported")?;
        let turned = decoder.orientation()?;
        let mut image = image::DynamicImage::from_decoder(decoder).context("this picture is damaged")?;
        image.apply_orientation(turned);
        let image = shrink(&image.into_rgb8(), PHOTO);
        let (ocr, analyser) = self.state().tools.clone().context("The app is still starting. Try again in a moment.")?;
        let mut reader = Reader::with(ocr, analyser);
        let words = reader.read_photo(&image)?;
        let (w, h) = image.dimensions();
        let frame = Frame { bounds: Bounds { x: 0, y: 0, w, h }, image: (w, h), cover: None, marks: reader.marks };
        self.log_words(words)?;
        Ok(Photo { image, frame, passages: reader.passages })
    }

    /// Adds what is known in another copy of the app. Returns how many words
    /// and kanji were new here.
    pub fn import_known(&self, file: &std::path::Path) -> Result<(usize, usize)> {
        let other = store::read_known(file)?;
        let mut new = (0, 0);
        self.change_known(|known| {
            new.0 = other.words.into_iter().filter(|w| known.words.insert(w.clone())).count();
            new.1 = other.kanji.into_iter().filter(|k| known.kanji.insert(*k)).count();
        })?;
        Ok(new)
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    pub fn list_windows(&self) {
        let _ = self.commands.send(Command::ListWindows);
    }

    pub fn watch(&self, window: Option<WindowInfo>) {
        let _ = self.commands.send(Command::Watch(window));
    }

    /// Switches the overlay on or off. Off also stops reading the window.
    pub fn toggle(&self) {
        let mut state = self.state();
        state.enabled = !state.enabled;
        if !state.enabled {
            state.frame = None;
            state.passages = Arc::default();
            state.picture = None;
        }
        drop(state);
        let _ = self.commands.send(Command::Wake);
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    // A panic elsewhere must not take the word log down with it.
    state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// How often the window is checked while things change on it.
const LOOK: Duration = Duration::from_millis(30);
/// How often it is checked once nothing has changed for `QUIET`.
const LOOK_QUIET: Duration = Duration::from_millis(100);
/// How often it is checked while only the scenery moves, and the pause
/// between readings then.
const LOOK_SCENERY: Duration = Duration::from_millis(70);
const REST: Duration = Duration::from_millis(400);
const QUIET: Duration = Duration::from_secs(4);
/// How long the picture must stay the same to count as settled. Shorter than
/// this, a browser may just not have drawn its next frame of scrolling yet.
const STILL: Duration = Duration::from_millis(50);
/// Longest wait for a moving page to settle before reading it anyway.
const SETTLE: Duration = Duration::from_millis(240);
/// The same while the whole window moves, which is mostly scrolling.
const SETTLE_MOVING: Duration = Duration::from_millis(900);
/// How long a film must stand still to count as paused.
const PAUSED: Duration = Duration::from_millis(1500);
/// Black pictures shorter than this are taken for a hiccup of the player.
const BLACKOUT: Duration = Duration::from_millis(250);
/// How long text must stay before its words are logged. Text that is still
/// being typed out would otherwise leave half words in the log.
const LOG_AFTER: Duration = Duration::from_millis(450);
/// How long the window must be still before small text is looked for.
const REFINE_AFTER: Duration = Duration::from_millis(250);

struct Worker {
    desktop: Desktop,
    reader: Reader,
    state: Arc<Mutex<State>>,
    changed: Changed,
    watching: bool,
    /// The last picture that differed from the one before, and when it was
    /// taken, while waiting for the window to settle.
    previous: Option<(Arc<RgbImage>, Instant)>,
    /// The picture before this one, and whether most looks lately found it moving.
    last: Option<Arc<RgbImage>>,
    motion: VecDeque<(Instant, bool)>,
    /// Watching a film rather than a page: see `video`.
    film: bool,
    ahead: Ahead,
    /// Since when a film shows the same picture, because it is paused.
    paused_since: Option<Instant>,
    /// When the picture last was not plain black.
    lit: Instant,
    /// Whether the window has the screen to itself, and when that was checked.
    exclusive: (bool, Instant),
    unsettled_since: Option<Instant>,
    last_change: Instant,
    /// Whether most of the window moved since `unsettled_since`.
    moving: bool,
    next_look: Instant,
    /// No reading before this, to leave the processor to the game.
    rest_until: Instant,
    /// Readings in a row that found nothing new, because only the scenery moves.
    fruitless: u32,
    /// Attempts in a row that did not work.
    failures: u32,
}

impl Worker {
    fn new(state: Arc<Mutex<State>>, changed: Changed) -> Result<Worker> {
        let reader = Reader::new()?;
        // Photos can be read even where windows can't be.
        lock(&state).tools = Some((reader.ocr.clone(), reader.analyser.clone()));
        Ok(Worker {
            desktop: Desktop::connect()?,
            reader,
            state,
            changed,
            watching: false,
            previous: None,
            last: None,
            motion: VecDeque::new(),
            film: false,
            ahead: Ahead::default(),
            paused_since: None,
            lit: Instant::now(),
            exclusive: (false, Instant::now()),
            unsettled_since: None,
            last_change: Instant::now(),
            moving: false,
            next_look: Instant::now(),
            rest_until: Instant::now(),
            fruitless: 0,
            failures: 0,
        })
    }

    fn run(&mut self, commands: &Receiver<Command>) {
        self.set_status(Status::Idle);
        self.list_windows();
        loop {
            let active = self.watching && lock(&self.state).enabled;
            let wait = if active {
                match self.last_change.elapsed() {
                    _ if self.film => LOOK,
                    quiet if quiet > QUIET => LOOK_QUIET,
                    _ if self.scenery() => LOOK_SCENERY,
                    _ => LOOK,
                }
            } else {
                Duration::from_secs(3600)
            };
            match commands.recv_timeout(wait) {
                Ok(Command::ListWindows) => self.list_windows(),
                Ok(Command::Watch(window)) => self.watch(window),
                Ok(Command::Wake) => {
                    self.previous = None;
                    self.last_change = Instant::now();
                    (self.changed)();
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if !self.watching || !lock(&self.state).enabled {
                continue;
            }
            let Err(problem) = self.tick() else {
                self.failures = 0;
                continue;
            };
            self.failures += 1;
            self.previous = None;
            // One can fail because the window was just being moved or resized.
            if self.failures > 3 {
                self.next_look = Instant::now() + Duration::from_secs(1);
                lock(&self.state).frame = None;
                self.set_status(Status::Failed(format!("{problem:#}")));
            }
        }
    }

    fn set_status(&self, status: Status) {
        let mut state = lock(&self.state);
        if state.status != status {
            state.status = status;
            drop(state);
            (self.changed)();
        }
    }

    fn list_windows(&mut self) {
        match self.desktop.windows() {
            Ok(windows) => {
                lock(&self.state).windows = windows;
                (self.changed)();
            }
            Err(problem) => self.set_status(Status::Failed(format!("{problem:#}"))),
        }
    }

    fn watch(&mut self, window: Option<WindowInfo>) {
        self.reader.forget();
        self.previous = None;
        self.last = None;
        self.motion.clear();
        self.film = false;
        self.ahead = Ahead::default();
        self.reader.follow(None);
        self.unsettled_since = None;
        self.last_change = Instant::now();
        self.next_look = Instant::now();
        self.watching = window.as_ref().is_some_and(|w| self.desktop.select(w.id).is_ok());
        let mut state = lock(&self.state);
        state.target = window;
        state.frame = None;
        state.passages = Arc::default();
        state.picture = None;
        state.delay = None;
        state.read_ahead = ReadAhead::default();
        state.subtitle_file = None;
        drop(state);
        self.set_status(if self.watching { Status::Watching } else { Status::Idle });
        (self.changed)();
    }

    fn tick(&mut self) -> Result<()> {
        let (bounds, cover) = match self.desktop.placement() {
            Placement::Shown { bounds, cover } => (bounds, cover),
            other => {
                lock(&self.state).frame = None;
                self.previous = None;
                if other == Placement::Closed {
                    self.watching = false;
                    self.set_status(Status::Closed);
                } else {
                    self.set_status(Status::Minimised);
                }
                return Ok(());
            }
        };
        let hidden = {
            let mut state = lock(&self.state);
            if let Some(frame) = &mut state.frame
                && (frame.bounds, frame.cover) != (bounds, cover)
            {
                (frame.bounds, frame.cover) = (bounds, cover);
                drop(state);
                (self.changed)();
                false
            } else {
                state.frame.is_none()
            }
        };
        if Instant::now() < self.next_look {
            return Ok(());
        }
        if let Some(timeline) = self.ahead.follow(&self.state, &self.desktop, &self.reader.analyser) {
            self.reader.follow(timeline);
            (self.changed)();
        }
        let image = Arc::new(self.desktop.capture()?);
        if self.exclusive.1.elapsed() > Duration::from_secs(1) {
            self.exclusive = (self.desktop.is_exclusive(), Instant::now());
        }
        self.set_status(if self.exclusive.0 { Status::Exclusive } else { Status::Watching });
        {
            let mut state = lock(&self.state);
            let wanted = state.picture_until.is_some_and(|until| until > Instant::now());
            state.picture = wanted.then(|| image.clone());
        }
        // Some players hand out a black picture now and then.
        if !is_black(&image) {
            self.lit = Instant::now();
        } else if self.film && self.lit.elapsed() < BLACKOUT {
            return Ok(());
        }
        self.notice_film(&image);
        if self.film {
            return self.watch_film(&image, bounds, cover, hidden);
        }

        // Take furigana off kanji that have changed or scrolled away at once.
        let text_changed = self.reader.check(&image);
        if text_changed {
            self.rest_until = Instant::now();
            self.fruitless = 0;
        }
        if text_changed || hidden {
            publish(&self.state, &self.changed, &self.reader, &image, bounds, cover);
        }
        if self.reader.changed_area(&image).is_none() {
            self.previous = None;
            self.unsettled_since = None;
            self.moving = false;
            self.log_words();
            if self.last_change.elapsed() > REFINE_AFTER && self.reader.refine(&image)? {
                publish(&self.state, &self.changed, &self.reader, &image, bounds, cover);
            }
            return Ok(());
        }
        self.last_change = Instant::now();
        // Text that is scrolling or still being typed out is read once it settles.
        let still = self.previous.as_ref().filter(|(p, _)| changed_tiles(p, &image).is_none()).map(|(_, at)| *at);
        let settled = still.is_some_and(|at| at.elapsed() >= STILL);
        let since = *self.unsettled_since.get_or_insert_with(Instant::now);
        self.moving |= self.previous.as_ref().is_some_and(|(p, _)| !mostly_same(p, &image));
        if !settled && since.elapsed() < if self.moving { SETTLE_MOVING } else { SETTLE } {
            if still.is_none() {
                self.previous = Some((image, Instant::now()));
            }
            return Ok(());
        }
        if Instant::now() < self.rest_until {
            return Ok(());
        }
        self.previous = None;
        self.unsettled_since = None;
        self.moving = false;

        let started = Instant::now();
        // While a page scrolls, only the time after it stops counts.
        let changed_at = still.unwrap_or(since);
        let title = lock(&self.state).target.as_ref().map(|t| t.title.clone()).unwrap_or_default();
        let (state, changed, desktop) = (&self.state, &self.changed, &mut self.desktop);
        let mut first = true;
        let before = self.reader.text();
        let finished = self.reader.update(&image, &title, |reader| {
            // Do not finish reading a page that has since scrolled away.
            if settled && desktop.capture().is_ok_and(|now| !mostly_same(&image, &now)) {
                return false;
            }
            if let Some(reader) = reader {
                if std::mem::take(&mut first) {
                    lock(state).delay = Some(changed_at.elapsed());
                }
                publish(state, changed, reader, &image, bounds, cover);
            }
            true
        })?;
        self.last_change = Instant::now();
        if !finished {
            self.unsettled_since = Some(Instant::now());
            return Ok(());
        }
        self.log_words();
        self.fruitless = if self.reader.text() == before { self.fruitless + 1 } else { 0 };
        if !settled {
            // Leave the processor mostly free for a game whose scene never settles.
            let rest = started.elapsed().mul_f32(1.5);
            self.rest_until = Instant::now() + if self.scenery() { rest.max(REST) } else { rest };
        }
        Ok(())
    }

    /// Switches between watching a page and watching a film.
    fn notice_film(&mut self, image: &Arc<RgbImage>) {
        let last = self.last.replace(image.clone());
        let Some(last) = last.filter(|l| l.dimensions() == image.dimensions()) else {
            self.motion.clear();
            if self.film {
                // The window was resized: every place is new.
                self.film = false;
                self.reader.forget();
            }
            return;
        };
        let regions = changed_regions(&last, image);
        if self.film {
            if !regions.is_empty() {
                self.paused_since = None;
            } else if self.paused_since.get_or_insert_with(Instant::now).elapsed() > PAUSED
                && !self.reader.video.is_scanning()
            {
                self.film = false;
                self.motion.clear();
                self.previous = None;
                self.unsettled_since = None;
                self.moving = false;
                self.reader.leave_film(image);
            }
            return;
        }
        let area: f32 = regions.iter().map(|r| r.w * r.h).sum();
        let share = area / (image.width() * image.height()) as f32;
        self.motion.push_back((Instant::now(), share > 0.06));
        // Once subtitles were seen in this window, a film is the likeliest.
        let long = if self.reader.video.is_known() || self.ahead.has_film() { Duration::from_millis(200) } else { Duration::from_millis(800) };
        while self.motion.front().is_some_and(|(at, _)| at.elapsed() > long + Duration::from_millis(300)) {
            self.motion.pop_front();
        }
        let lasted = self.motion.front().is_some_and(|(at, _)| at.elapsed() >= long);
        let moving = self.motion.iter().filter(|(_, moving)| *moving).count();
        if lasted && moving >= 4 && moving * 10 >= self.motion.len() * 6 && scrolled(&last, image, whole(image)).is_none() {
            self.film = true;
            self.paused_since = None;
            self.reader.video.restart();
        }
    }

    fn watch_film(
        &mut self,
        image: &Arc<RgbImage>,
        bounds: Bounds,
        cover: Option<Bounds>,
        hidden: bool,
    ) -> Result<()> {
        self.last_change = Instant::now();
        let title = lock(&self.state).target.as_ref().map(|t| t.title.clone()).unwrap_or_default();
        let (state, changed, since) = (&self.state, &self.changed, self.last_change);
        let show = |reader: &Reader| {
            if reader.lines.iter().any(|k| k.read_at > since) {
                // The text was first seen, but not yet read, one look earlier.
                lock(state).delay = Some(since.elapsed() + LOOK);
            }
            publish(state, changed, reader, image, bounds, cover);
        };
        if self.reader.watch_film(image, &title, show)? || hidden {
            show(&self.reader);
        }
        self.log_words();
        Ok(())
    }

    /// Whether only the scenery seems to be moving.
    fn scenery(&self) -> bool {
        self.fruitless > 2
    }

    /// Moves words that have stayed on screen for a moment to the log.
    fn log_words(&mut self) {
        let seen = self.reader.settled_words();
        if seen.is_empty() {
            return;
        }
        {
            let mut state = lock(&self.state);
            seen.into_iter().for_each(|entry| state.session.record(entry));
        }
        if let Err(problem) = store::save("session.json", || lock(&self.state).session.clone()) {
            eprintln!("{problem:#}");
        }
        (self.changed)();
    }
}

fn publish(
    state: &Mutex<State>,
    changed: &Changed,
    reader: &Reader,
    image: &RgbImage,
    bounds: Bounds,
    cover: Option<Bounds>,
) {
    let marks = reader.marks.iter().filter(|m| m.current).cloned().collect();
    let mut state = lock(state);
    // It may have been switched off while the window was being read.
    if state.enabled {
        state.passages = reader.passages.clone();
        state.frame = Some(Frame { bounds, cover, image: image.dimensions(), marks });
    }
    drop(state);
    changed();
}

#[derive(Clone)]
struct KnownLine {
    line: Line,
    look: Vec<u8>,
    read_at: Instant,
    logged: bool,
    /// Set for letters over a moving picture.
    over: Option<Over>,
    /// The subtitle this is, if they were read ahead.
    cue: Option<usize>,
    /// The side its furigana went to. They stay there while there is room.
    other_side: bool,
}

impl KnownLine {
    fn new(line: Line, look: Vec<u8>) -> KnownLine {
        KnownLine { line, look, read_at: Instant::now(), logged: false, over: None, cue: None, other_side: false }
    }
}

/// A search for small text that runs while the window is still.
struct Refining {
    area: Rect,
    /// `Reader::version` when it started; the result is void after a change.
    version: u64,
    found: Receiver<Result<Vec<Rect>>>,
}

/// Turns pictures of a window into furigana marks, reusing what has not changed.
pub struct Reader {
    ocr: Arc<Ocr>,
    analyser: Arc<Analyser>,
    dictionary: Dictionary,
    /// The picture that `lines` was read from.
    reference: Option<RgbImage>,
    version: u64,
    lines: Vec<KnownLine>,
    /// Where something that looks like text could not be read. Furigana should
    /// not cover that either.
    unread: Vec<Rect>,
    pub marks: Vec<Mark>,
    /// Words on screen, with the lines their paragraph is made of.
    words: Vec<(Vec<usize>, Entry)>,
    pub passages: Arc<Vec<Passage>>,
    /// Where text was only searched for quickly.
    coarse: Option<Rect>,
    refining: Option<Refining>,
    video: Video,
}

impl Reader {
    pub fn new() -> Result<Reader> {
        Ok(Reader::with(Arc::new(Ocr::new()?), Arc::new(Analyser::new()?)))
    }

    fn with(ocr: Arc<Ocr>, analyser: Arc<Analyser>) -> Reader {
        Reader {
            ocr,
            analyser,
            dictionary: Dictionary::default(),
            reference: None,
            version: 0,
            lines: Vec::new(),
            unread: Vec::new(),
            marks: Vec::new(),
            words: Vec::new(),
            passages: Arc::default(),
            coarse: None,
            refining: None,
            video: Video::default(),
        }
    }

    /// Reads a photo completely. Returns the words in it.
    pub fn read_photo(&mut self, image: &RgbImage) -> Result<Vec<Entry>> {
        self.update(image, "Photo", |_| true)?;
        // Large pictures are searched for small text in a second step.
        while self.coarse.is_some() || self.refining.is_some() {
            self.refine(image)?;
            thread::sleep(Duration::from_millis(10));
        }
        Ok(self.words.iter().map(|(_, entry)| entry.clone()).collect())
    }

    fn forget(&mut self) {
        self.reference = None;
        self.version += 1;
        self.lines.clear();
        self.unread.clear();
        self.marks.clear();
        self.words.clear();
        self.passages = Arc::default();
        self.coarse = None;
        let timeline = self.video.timeline.take();
        self.video = Video::default();
        self.video.timeline = timeline;
    }

    fn changed_area(&self, image: &RgbImage) -> Option<Rect> {
        match &self.reference {
            Some(reference) if reference == image => None,
            Some(reference) if reference.dimensions() == image.dimensions() => changed_tiles(reference, image),
            _ => Some(whole(image)),
        }
    }

    /// Notes which marks still have their kanji under them. Returns whether
    /// that is different from before.
    fn check(&mut self, image: &RgbImage) -> bool {
        if self.reference.as_ref() == Some(image) && self.marks.iter().all(|m| m.current) {
            return false;
        }
        let same_size = self.reference.as_ref().is_some_and(|r| r.dimensions() == image.dimensions());
        let mut different = false;
        for mark in &mut self.marks {
            let current = same_size
                && match mark.line.and_then(|l| self.lines[l].over.as_ref()) {
                    Some(over) => over.is_present(image),
                    None => looks_alike(&mark.look, &look(image, mark.kanji), 12),
                };
            different |= current != mark.current;
            mark.current = current;
        }
        different
    }

    /// Uses other subtitles, or none, from now on.
    fn follow(&mut self, timeline: Option<Timeline>) {
        self.video.timeline = timeline;
        self.lines.iter_mut().for_each(|k| k.cue = None);
    }

    /// Goes on as with any page after a film was paused. What is on screen now
    /// has all been read.
    fn leave_film(&mut self, image: &RgbImage) {
        self.reference = Some(image.clone());
        self.version += 1;
        self.coarse = None;
        self.video.restart();
    }

    /// Everything on screen, to tell whether a reading found anything new.
    fn text(&self) -> Vec<String> {
        let mut text: Vec<String> = self.lines.iter().map(|k| k.line.text()).collect();
        text.sort_unstable();
        text
    }

    /// Words whose whole paragraph has been on screen for a moment.
    pub fn settled_words(&mut self) -> Vec<Entry> {
        let lines = &self.lines;
        let ready = |paragraph: &[usize]| {
            paragraph.iter().all(|&l| lines[l].read_at.elapsed() >= LOG_AFTER)
                && paragraph.iter().any(|&l| !lines[l].logged)
        };
        let (ready, rest) = std::mem::take(&mut self.words).into_iter().partition(|(p, _)| ready(p));
        self.words = rest;
        let ready: Vec<(Vec<usize>, Entry)> = ready;
        for (paragraph, _) in &ready {
            paragraph.iter().for_each(|&l| self.lines[l].logged = true);
        }
        ready.into_iter().map(|(_, entry)| entry).collect()
    }

    /// Reads whatever changed. Calls `progress` with itself whenever there are
    /// new marks, and without between long steps. If that returns false, the
    /// picture is out of date: everything is put back and this returns false.
    pub fn update(
        &mut self,
        image: &RgbImage,
        source: &str,
        mut progress: impl FnMut(Option<&Reader>) -> bool,
    ) -> Result<bool> {
        if self.follow_scroll(image) {
            self.annotate(image, source);
            self.check(image);
            if !progress(Some(self)) {
                return Ok(false);
            }
        }
        let resized = self.reference.as_ref().is_none_or(|r| r.dimensions() != image.dimensions());
        let changed = match &self.reference {
            Some(reference) if !resized => changed_regions(reference, image),
            _ => vec![whole(image)],
        };
        if changed.is_empty() {
            return Ok(true);
        }
        self.version += 1;
        let areas = if resized { changed } else { self.areas_to_read(image, changed) };

        let full = Ocr::detection_scale(image.width(), image.height());
        if resized {
            self.coarse = None;
        }
        let mut found = Vec::new();
        for &area in &areas {
            let part = ocr::crop(image, area);
            let scale = Ocr::quick_scale(part.width(), part.height()).min(full);
            if scale < full * 0.9 {
                self.coarse = Some(self.coarse.map_or(area, |c| c.union(&area)));
            }
            found.extend(place(self.ocr.find_lines(&part, scale, false)?, area));
        }
        if !progress(None) {
            return Ok(false);
        }
        let before = (self.lines.clone(), self.reference.take());
        let (redo, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.lines)
            .into_iter()
            .partition(|k| {
                let followed = k.over.as_ref().is_some_and(|o| o.is_present(image));
                resized || !followed && areas.iter().any(|a| within(&k.line.rect, a))
            });
        self.lines = kept;
        self.unread.retain(|r| !resized && !areas.iter().any(|a| within(r, a)));
        self.reference = Some(image.clone());
        let finished = self.read(image, source, found, &redo, progress)?;
        if !finished {
            (self.lines, self.reference) = before;
            self.marks.clear();
            self.words.clear();
        }
        Ok(finished)
    }

    /// Grows changed regions until they do not cut through a line, and joins
    /// those that then overlap.
    fn areas_to_read(&self, image: &RgbImage, changed: Vec<Rect>) -> Vec<Rect> {
        const MARGIN: f32 = 28.0;
        let (w, h) = (image.width() as f32, image.height() as f32);
        let pad = |r: Rect| {
            let (x, y) = ((r.x - MARGIN).max(0.0), (r.y - MARGIN).max(0.0));
            Rect { x, y, w: (r.right() + MARGIN).min(w) - x, h: (r.bottom() + MARGIN).min(h) - y }
        };
        let grow = |mut area: Rect| {
            while let Some(cut) =
                self.lines.iter().map(|k| k.line.rect).find(|r| area.overlaps(r) && area.union(r) != area)
            {
                area = area.union(&cut);
            }
            area
        };
        let mut areas = join(changed.into_iter().map(|r| pad(grow(pad(r)))).collect(), 0.0);
        // Joining can make an area reach another line.
        loop {
            let grown = join(areas.iter().map(|&r| grow(r)).collect(), 0.0);
            if grown == areas {
                break;
            }
            areas = grown;
        }
        if areas.iter().map(|r| r.w * r.h).sum::<f32>() > w * h * 0.6 { vec![whole(image)] } else { areas }
    }

    /// Adds the lines at `found`, reusing those in `redo` that are unchanged.
    fn read(
        &mut self,
        image: &RgbImage,
        source: &str,
        found: Vec<Rect>,
        redo: &[KnownLine],
        mut progress: impl FnMut(Option<&Reader>) -> bool,
    ) -> Result<bool> {
        let mut fresh = Vec::new();
        for rect in found {
            if self.lines.iter().any(|k| overlap(&k.line.rect, &rect) > 0.5) {
                continue;
            }
            // The same words in the same place do not need to be read again.
            let look = look(image, rect);
            match redo.iter().find(|k| nearly(&k.line.rect, &rect) && looks_alike(&k.look, &look, 40)) {
                Some(same) => self.lines.push(same.clone()),
                None => fresh.push(rect),
            }
        }
        if fresh.is_empty() {
            self.annotate(image, source);
            progress(Some(self));
        }
        // On a page full of text, show the first lines while reading the rest.
        let at_once = self.ocr.lines_at_once();
        let (first, rest) = fresh.split_at(at_once.min(fresh.len()));
        for batch in first.chunks(at_once).chain(rest.chunks(at_once * 3)) {
            for (rect, line) in batch.iter().zip(self.ocr.read_lines(image, batch)?) {
                let Some(line) = line.filter(|l| !cut_off(image, l)) else {
                    self.unread.push(*rect);
                    continue;
                };
                let look = look(image, line.rect);
                self.lines.push(KnownLine::new(line, look));
            }
            self.annotate(image, source);
            if !progress(Some(self)) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Looks again, in full detail and in the background, where text was only
    /// searched for quickly. Returns whether there are new marks.
    pub fn refine(&mut self, image: &RgbImage) -> Result<bool> {
        if let Some(refining) = &self.refining {
            let Ok(found) = refining.found.try_recv() else { return Ok(false) };
            let (area, current) = (refining.area, refining.version == self.version);
            self.refining = None;
            if !current {
                return Ok(false);
            }
            self.coarse = None;
            let found = place(found?, area);
            // A quick box that turns out to hold several lines was wrong.
            let parts = |r: Rect| found.iter().filter(move |f| f.w.min(f.h) > r.w.min(r.h) * 0.3 && overlap(&r, f) > 0.6);
            self.lines.retain(|k| parts(k.line.rect).count() < 2);
            let new = found
                .into_iter()
                .filter(|f| !self.lines.iter().any(|k| overlap(&k.line.rect, f) > 0.3))
                .collect::<Vec<_>>();
            self.unread.retain(|r| !new.iter().any(|f| overlap(r, f) > 0.3));
            if new.is_empty() {
                return Ok(false);
            }
            let source = self.words.first().map(|(_, w)| w.source.clone()).unwrap_or_default();
            self.read(image, &source, new, &[], |_| true)?;
            return Ok(true);
        }
        if let Some(area) = self.coarse {
            let (sender, found) = channel();
            let part = ocr::crop(image, area);
            let scale = Ocr::detection_scale(image.width(), image.height());
            let ocr = self.ocr.clone();
            thread::spawn(move || sender.send(ocr.find_lines(&part, scale, true)));
            self.refining = Some(Refining { area, version: self.version, found });
        }
        Ok(false)
    }

    /// If the page scrolled up or down, moves the known lines along with it, so
    /// that only the newly visible strip has to be read.
    fn follow_scroll(&mut self, image: &RgbImage) -> bool {
        let Some(reference) = self.reference.as_mut().filter(|r| r.dimensions() == image.dimensions()) else {
            return false;
        };
        let Some(area) = changed_tiles(reference, image) else { return false };
        let Some((from, to, dy)) = scrolled(reference, image, area) else { return false };
        // Move the old picture too; what still differs then is really new.
        let old = reference.clone();
        for y in area.y as i64..area.bottom() as i64 {
            let source = y - i64::from(dy);
            if source >= area.y as i64 && source < area.bottom() as i64 {
                let row = |y: i64| {
                    let start = (y as usize * image.width() as usize + from as usize) * 3;
                    start..start + (to - from) as usize * 3
                };
                reference.as_mut()[row(y)].copy_from_slice(&old.as_raw()[row(source)]);
            }
        }
        let moving = Rect { x: from as f32, w: (to - from) as f32, ..area };
        self.lines.retain_mut(|k| {
            if within(&k.line.rect, &moving) {
                k.line.shift(dy as f32);
            }
            let r = k.line.rect;
            let visible = r.y >= 0.0 && r.bottom() <= image.height() as f32;
            visible && k.over.is_none() && looks_alike(&k.look, &look(image, r), 40)
        });
        for rect in self.unread.iter_mut().filter(|r| within(r, &moving)) {
            rect.y += dy as f32;
        }
        self.unread.retain(|r| r.bottom() > 0.0 && r.y < image.height() as f32);
        if let Some(coarse) = &mut self.coarse {
            *coarse = coarse.union(&moving);
        }
        self.version += 1;
        !self.lines.is_empty()
    }

    /// Rebuilds the marks and words from the lines.
    fn annotate(&mut self, image: &RgbImage, source: &str) {
        let lines: Vec<&Line> = self.lines.iter().map(|k| &k.line).collect();
        let (body, mut printed) = split_printed(&lines);
        printed.extend(lines.iter().flat_map(|l| l.printed.iter().copied()));
        let ink: Vec<Rect> = self
            .lines
            .iter()
            .map(|k| k.over.as_ref().map_or_else(|| ink_box(image, &k.line), |o| o.ink))
            .collect();
        let mut marks = Vec::new();
        // The line that each mark belongs to.
        let mut owners = Vec::new();
        let mut words = Vec::new();
        let mut passages = Vec::new();
        let mut groups = paragraphs(&lines, &body);
        // Lines of one subtitle belong together, however they are laid out.
        for cue in self.lines.iter().filter_map(|k| k.cue).collect::<std::collections::BTreeSet<_>>() {
            let mut group: Vec<usize> = body.iter().copied().filter(|&l| self.lines[l].cue == Some(cue)).collect();
            group.sort_by(|&a, &b| lines[a].rect.y.total_cmp(&lines[b].rect.y));
            groups.iter_mut().for_each(|g| g.retain(|l| !group.contains(l)));
            groups.push(group);
        }
        groups.retain(|g| !g.is_empty());
        for paragraph in groups {
            // Where each character of the joined text came from.
            let glyphs: Vec<(usize, usize)> =
                paragraph.iter().flat_map(|&l| (0..lines[l].glyphs.len()).map(move |g| (l, g))).collect();
            let text: String = glyphs.iter().map(|&(l, g)| lines[l].glyphs[g].ch).collect();
            let ready = self.video.timeline.as_ref().and_then(|t| t.library.readings.get(&text)).cloned();
            let found = ready.unwrap_or_else(|| self.analyser.words(&text, &mut self.dictionary));
            // Read from top to bottom, and vertical text from right to left.
            let first = lines[paragraph[0]];
            let place = if first.vertical { (first.rect.y + first.rect.h, -first.rect.x) } else { (first.rect.y, first.rect.x) };
            passages.push((place, Passage { text: text.clone(), words: found.clone() }));
            for word in found {
                for ruby in &word.ruby {
                    // A word can wrap; give each line its share of the kana.
                    let places = &glyphs[ruby.range.clone()];
                    let kana: Vec<char> = ruby.kana.chars().collect();
                    let mut start = 0;
                    while start < places.len() {
                        let first = start;
                        let line = places[start].0;
                        let end = places[start..].iter().position(|p| p.0 != line).map_or(places.len(), |n| start + n);
                        let share = |i: usize| (kana.len() * i).div_ceil(places.len());
                        let rect = places[start..end]
                            .iter()
                            .map(|&(l, g)| lines[l].glyphs[g].rect)
                            .reduce(|a, b| a.union(&b))
                            .unwrap_or_default();
                        let vertical = lines[line].vertical;
                        let kanji = if vertical {
                            // A stray stroke in the column must not push the kana away.
                            let own = own_right(image, &rect) + rect.w * 0.08;
                            Rect { x: ink[line].x, w: ink[line].right().min(own) - ink[line].x, ..rect }
                        } else {
                            Rect { y: ink[line].y, h: ink[line].h, ..rect }
                        };
                        start = end;
                        if printed.iter().any(|p| labels(p, &kanji, vertical)) {
                            continue;
                        }
                        let over = self.lines[line].over.as_ref();
                        owners.push(line);
                        marks.push(Mark {
                            kanji,
                            room: 0.0,
                            other_side: false,
                            line: over.map(|_| line),
                            vertical,
                            kana: kana[share(first)..share(end)].iter().collect(),
                            style: over.map_or_else(|| colour::style(&ocr::crop(image, rect)), Over::style),
                            lemma: word.lemma.clone(),
                            reading: word.reading.clone(),
                            look: look(image, kanji),
                            current: true,
                        });
                    }
                }
                let entry = Entry {
                    surface: text.chars().skip(word.range.start).take(word.range.len()).collect(),
                    sentence: sentence(&text, &word.range),
                    lemma: word.lemma,
                    reading: word.reading,
                    source: source.to_string(),
                    ..Entry::default()
                };
                words.push((paragraph.clone(), entry));
            }
        }
        let mut taken = ink;
        // What was only found, but not read, has a margin around it.
        let shrink = |r: &Rect| {
            let by = r.w.min(r.h) * 0.12;
            Rect { x: r.x + by, y: r.y + by, w: r.w - 2.0 * by, h: r.h - 2.0 * by }
        };
        taken.extend(self.unread.iter().chain(self.lines.iter().flat_map(|k| &k.line.printed)).map(shrink));
        taken.extend(self.video.other_text().map(|r| shrink(&r)));
        let before: Vec<bool> = self.lines.iter().map(|k| k.other_side).collect();
        let films: Vec<bool> = self.lines.iter().map(|k| k.over.is_some()).collect();
        let sides = find_room(&mut marks, &owners, &taken, &before, &films, whole(image));
        self.lines.iter_mut().zip(sides).for_each(|(k, side)| k.other_side = side);
        self.marks = marks;
        self.words = words;
        passages.sort_by(|(a, _), (b, _)| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        self.passages = Arc::new(passages.into_iter().map(|(_, passage)| passage).collect());
    }
}

/// Separates lines of text from furigana the page itself prints beside them.
fn split_printed(lines: &[&Line]) -> (Vec<usize>, Vec<Rect>) {
    let is_printed = |small: &Line| {
        let kanji = small.glyphs.iter().any(|g| crate::text::is_kanji(g.ch));
        !kanji
            && lines.iter().any(|l| {
                l.size() > small.rect.w.min(small.rect.h) * 1.6 && labels(&small.rect, &l.rect, l.vertical)
            })
    };
    let (printed, body): (Vec<usize>, Vec<usize>) = (0..lines.len()).partition(|&i| is_printed(lines[i]));
    (body, printed.into_iter().map(|i| lines[i].rect).collect())
}

/// Whether `small` is where furigana for `text` would be.
fn labels(small: &Rect, text: &Rect, vertical: bool) -> bool {
    let (beside, along) = if vertical {
        ((small.x - text.right()).abs() < text.w * 0.4, small.bottom().min(text.bottom()) - small.y.max(text.y))
    } else {
        ((text.y - small.bottom()).abs() < text.h * 0.4, small.right().min(text.right()) - small.x.max(text.x))
    };
    let shorter = if vertical { small.h.min(text.h) } else { small.w.min(text.w) };
    beside && along > shorter * 0.4
}

fn whole(image: &RgbImage) -> Rect {
    Rect { x: 0.0, y: 0.0, w: image.width() as f32, h: image.height() as f32 }
}

/// Moves rectangles found in a cut-out back to where it was cut from.
fn place(found: Vec<Rect>, area: Rect) -> Vec<Rect> {
    found.into_iter().map(|r| Rect { x: r.x + area.x.floor(), y: r.y + area.y.floor(), ..r }).collect()
}

/// Whether the middle of `r` is inside `area`.
fn within(r: &Rect, area: &Rect) -> bool {
    let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    cx >= area.x && cx <= area.right() && cy >= area.y && cy <= area.bottom()
}

/// Whether a row is only what the window edge leaves of taller text, such as
/// the first characters of several columns.
fn cut_off(image: &RgbImage, line: &Line) -> bool {
    let (r, height) = (line.rect, image.height() as f32);
    if line.vertical {
        return false;
    }
    let background = colour::background(&ocr::crop(image, r));
    let inked = |y: f32| {
        let strip = ocr::crop(image, Rect { y, h: 3.0, ..r });
        let ink = strip.pixels().filter(|p| colour::distance(p.0, background) > 90.0).count() as f32;
        // Much more than text would have is a picture or a border.
        (0.04..0.6).contains(&(ink / (strip.width() * strip.height()) as f32))
    };
    r.bottom() > height - r.h && inked(height - 3.0) || r.y < r.h && inked(0.0)
}

/// Finds how far a page scrolled between two pictures. Returns the range of
/// columns that moved, and the distance downwards.
fn scrolled(before: &RgbImage, after: &RgbImage, area: Rect) -> Option<(u32, u32, i32)> {
    const BANDS: u32 = 8;
    let (left, width) = (area.x as u32, area.w as u32);
    if width < 160 || area.h < 120.0 {
        return None;
    }
    let edge = |band: u32| left + width * band / BANDS;
    // One number per row of a band; rows of a single colour say nothing.
    let rows = |image: &RgbImage, band: u32| -> Vec<Option<u64>> {
        (area.y as u32..area.bottom() as u32)
            .map(|y| {
                let at = |x: u32| (y as usize * image.width() as usize + x as usize) * 3;
                let row = &image.as_raw()[at(edge(band))..at(edge(band + 1))];
                let plain = row.as_chunks::<3>().0.iter().all(|p| p == &row[..3]);
                (!plain).then(|| {
                    row.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &b| (hash ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
                })
            })
            .collect()
    };
    let mut votes: HashMap<i32, [u32; BANDS as usize]> = HashMap::new();
    let mut telling = [0; BANDS as usize];
    for band in 0..BANDS {
        let mut places: HashMap<u64, Option<i32>> = HashMap::new();
        for (y, hash) in rows(before, band).into_iter().enumerate() {
            if let Some(hash) = hash {
                // Rows that occur twice could have come from either place.
                places.entry(hash).and_modify(|p| *p = None).or_insert(Some(y as i32));
            }
        }
        for (y, hash) in rows(after, band).into_iter().enumerate() {
            let Some(hash) = hash else { continue };
            telling[band as usize] += 1;
            if let Some(Some(old)) = places.get(&hash) {
                votes.entry(y as i32 - old).or_default()[band as usize] += 1;
            }
        }
    }
    let (dy, count) = votes.into_iter().filter(|(dy, _)| *dy != 0).max_by_key(|(_, c)| c.iter().sum::<u32>())?;
    // The new strip matches nothing, so expect fewer matches for long jumps.
    let overlap = 1.0 - dy.unsigned_abs() as f32 / area.h;
    let moved = |b: usize| count[b] as f32 > (telling[b] as f32 * overlap * 0.4).max(3.0);
    let first = (0..BANDS as usize).find(|&b| moved(b))?;
    let last = (0..BANDS as usize).rfind(|&b| moved(b))?;
    Some((edge(first as u32), edge(last as u32 + 1), dy))
}


/// Least room for furigana that are readable without touching other text, as a
/// share of the text height; and the same over a film, where subtitles have
/// more space around them.
const ENOUGH: f32 = 0.36;
const ENOUGH_FILM: f32 = 0.5;

/// Free space between a word and what is nearest on one side of it, and which
/// of `taken` that is.
fn gap(taken: &[Rect], own: usize, mark: &Mark, other_side: bool, screen: Rect) -> (f32, Option<usize>) {
    let k = mark.kanji;
    // Seen along the text: start and end; and away from it: near and far edge.
    let view = |r: &Rect| match (mark.vertical, other_side) {
        (false, false) => (r.x, r.right(), -r.bottom(), -r.y),
        (false, true) => (r.x, r.right(), r.y, r.bottom()),
        (true, false) => (r.y, r.bottom(), r.x, r.right()),
        (true, true) => (r.y, r.bottom(), -r.right(), -r.x),
    };
    let (start, end, _, edge) = view(&k);
    let height = if mark.vertical { k.w } else { k.h };
    // Long furigana reach over both ends of their word.
    let more = ((mark.kana.chars().count() as f32 * height * 0.5 - (end - start)) / 2.0).clamp(0.0, height * 0.3);
    let nearest = taken
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != own)
        .filter_map(|(i, r)| {
            let (from, to, near, far) = view(r);
            let beside = from < end + more && to > start - more;
            // Boxes are not exact, so what is on that side can reach in a little.
            (beside && near > edge - height * 0.3 && far > edge).then_some(((near - edge).max(0.0), i))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0));
    let limit = view(&screen).3 - edge;
    match nearest {
        Some((gap, i)) if gap < limit => (gap, Some(i)),
        _ => (limit, None),
    }
}

/// Decides on which side of its text each mark goes, so that it does not cover
/// other text. All of a line go to the same side if they can. `owners` has the
/// line of each mark; `taken` starts with the lines. Returns which lines use
/// the other side.
fn find_room(marks: &mut [Mark], owners: &[usize], taken: &[Rect], before: &[bool], films: &[bool], screen: Rect) -> Vec<bool> {
    let mut sides = vec![false; before.len()];
    let mut order: Vec<usize> = (0..before.len()).filter(|l| owners.contains(l)).collect();
    // From top to bottom; columns from right to left.
    let place = |l: &usize| {
        let vertical = owners.iter().position(|o| o == l).is_some_and(|i| marks[i].vertical);
        if vertical { -taken[*l].right() } else { taken[*l].y }
    };
    order.sort_by(|a, b| place(a).total_cmp(&place(b)));
    // The second time, it is known which spaces the next line leaves alone.
    for line in order.repeat(2) {
        let own: Vec<usize> = (0..marks.len()).filter(|&i| owners[i] == line).collect();
        let enough = if films[line] { ENOUGH_FILM } else { ENOUGH };
        let rooms: Vec<[f32; 2]> = own
            .iter()
            .map(|&i| {
                let (usual, above) = gap(taken, line, &marks[i], false, screen);
                let (other, under) = gap(taken, line, &marks[i], true, screen);
                // Two lines may share the space between them.
                let shared = above.is_some_and(|l| sides.get(l) == Some(&true));
                let wanted = under.is_some_and(|l| owners.contains(&l) && !sides[l]);
                [if shared { usual / 2.0 } else { usual }, if wanted { other / 2.0 } else { other }]
            })
            .collect();
        let need = |i: usize| enough * if marks[i].vertical { marks[i].kanji.w } else { marks[i].kanji.h };
        let fits = |side: usize| own.iter().zip(&rooms).all(|(&i, room)| room[side] >= need(i));
        let whole_line = if before[line] && fits(1) {
            Some(true)
        } else if fits(0) {
            Some(false)
        } else if fits(1) {
            Some(true)
        } else {
            None
        };
        let chosen: Vec<bool> = own
            .iter()
            .zip(&rooms)
            .map(|(&i, room)| whole_line.unwrap_or(room[0] < need(i) && room[1] > room[0] * 1.2))
            .collect();
        for ((&i, room), &other_side) in own.iter().zip(&rooms).zip(&chosen) {
            marks[i].other_side = other_side;
            marks[i].room = room[usize::from(other_side)];
        }
        sides[line] = chosen.contains(&true);
    }
    sides
}

/// The detected box has a margin; this trims it to the height (or width) of the ink.
fn ink_box(image: &RgbImage, line: &Line) -> Rect {
    let r = line.rect;
    let crop = ocr::crop(image, r);
    let background = colour::background(&crop);
    let (length, across) = if line.vertical { (crop.height(), crop.width()) } else { (crop.width(), crop.height()) };
    let inked = |a: u32| {
        let hits = (0..length)
            .filter(|&l| {
                let (x, y) = if line.vertical { (a, l) } else { (l, a) };
                colour::distance(crop.get_pixel(x, y).0, background) > 80.0
            })
            .count();
        hits as f32 > length as f32 * 0.015 && (hits as f32) < length as f32 * 0.9
    };
    let limit = (across as f32 * 0.25) as u32;
    let first = (0..limit).find(|&a| inked(a)).unwrap_or(limit / 2);
    let last = (0..limit).find(|&a| inked(across - 1 - a)).unwrap_or(limit / 2);
    let size = across.saturating_sub(first + last).max(1) as f32;
    if line.vertical {
        Rect { x: r.x + first as f32, w: size, ..r }
    } else {
        Rect { y: r.y + first as f32, h: size, ..r }
    }
}

/// The right end of the ink of some characters in a column.
fn own_right(image: &RgbImage, rect: &Rect) -> f32 {
    let crop = ocr::crop(image, *rect);
    let background = colour::background(&crop);
    let inked = |x: &u32| {
        (0..crop.height()).filter(|&y| colour::distance(crop.get_pixel(*x, y).0, background) > 80.0).count() > 1
    };
    // Neighbouring columns can reach into the edge of the cut-out.
    let end = (crop.width() / 2..crop.width()).filter(inked).fold(None, |end: Option<u32>, x| match end {
        Some(end) if x > end + 3 => Some(end),
        _ => Some(x),
    });
    rect.x + end.map_or(rect.w, |x| x as f32 + 1.0)
}

/// Groups lines that are one wrapped piece of text, so words and sentences
/// that continue on the next line stay whole. Menus stay separate.
fn paragraphs(lines: &[&Line], members: &[usize]) -> Vec<Vec<usize>> {
    // Describe both directions the same way: `along` the text and `across` lines.
    let along = |l: &Line| if l.vertical { (l.rect.y, l.rect.bottom()) } else { (l.rect.x, l.rect.right()) };
    let across = |l: &Line| if l.vertical { -l.rect.right() } else { l.rect.y };
    let mut order = members.to_vec();
    order.sort_by(|&a, &b| {
        across(lines[a]).total_cmp(&across(lines[b])).then(along(lines[a]).0.total_cmp(&along(lines[b]).0))
    });
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for &next in &order {
        let b = lines[next];
        let size = b.size();
        let previous = groups.iter_mut().rev().find(|group| {
            let a = lines[group[group.len() - 1]];
            let step = across(b) - across(a);
            a.vertical == b.vertical
                && (a.size() - size).abs() < size * 0.25
                && step > size * 0.7
                && step < size * 2.6
                && (along(a).0 - along(b).0).abs() < size * 1.6
                // The line above is full, so its text runs on into this one.
                // Speech bubbles break columns anywhere, so any length will do.
                && (b.vertical
                    || along(a).1 - along(a).0 > size * 7.0 && along(a).1 > along(b).1 - size * 1.8)
        });
        match previous {
            Some(group) => group.push(next),
            None => groups.push(vec![next]),
        }
    }
    groups
}

fn overlap(a: &Rect, b: &Rect) -> f32 {
    let w = a.right().min(b.right()) - a.x.max(b.x);
    let h = a.bottom().min(b.bottom()) - a.y.max(b.y);
    (w.max(0.0) * h.max(0.0)) / (a.w * a.h).min(b.w * b.h).max(1.0)
}

fn nearly(a: &Rect, b: &Rect) -> bool {
    let close = |p: f32, q: f32| (p - q).abs() <= 2.0;
    close(a.x, b.x) && close(a.y, b.y) && close(a.w, b.w) && close(a.h, b.h)
}

/// A small grey thumbnail used to tell whether a line still says the same.
fn look(image: &RgbImage, rect: Rect) -> Vec<u8> {
    let crop = ocr::crop(image, rect);
    let long = |n: u32| (n / 4).clamp(8, 256);
    let small = imageops::thumbnail(&crop, long(crop.width()), long(crop.height()));
    small.pixels().map(|p| colour::luminance(p.0) as u8).collect()
}

/// Allows one in `strictness` pixels to differ.
fn looks_alike(a: &[u8], b: &[u8], strictness: usize) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let different = a.iter().zip(b).filter(|(a, b)| a.abs_diff(**b) > 40).count();
    different * strictness <= a.len()
}

/// Whether a picture is all black, judging by some of its pixels.
fn is_black(image: &RgbImage) -> bool {
    let (w, h) = image.dimensions();
    let at = |n: u32, of: u32, length: u32| length * (2 * n + 1) / (2 * of);
    // The edges can show a title bar and buttons.
    (4..28).all(|y| (2..46).all(|x| image.get_pixel(at(x, 48, w), at(y, 32, h)).0.iter().all(|&c| c < 10)))
}

/// Whether most of the window still shows the same thing.
fn mostly_same(a: &RgbImage, b: &RgbImage) -> bool {
    changed_tiles(a, b).is_none_or(|area| area.w * area.h < (b.width() * b.height()) as f32 * 0.4)
}

/// Joins rectangles that are at most `gap` apart until none are.
fn join(rects: Vec<Rect>, gap: f32) -> Vec<Rect> {
    let mut joined: Vec<Rect> = Vec::new();
    for mut rect in rects {
        while let Some(i) = joined.iter().position(|j| {
            j.x <= rect.right() + gap
                && rect.x <= j.right() + gap
                && j.y <= rect.bottom() + gap
                && rect.y <= j.bottom() + gap
        }) {
            rect = rect.union(&joined.swap_remove(i));
        }
        joined.push(rect);
    }
    joined
}

/// The area that differs between two pictures of the same size.
fn changed_tiles(a: &RgbImage, b: &RgbImage) -> Option<Rect> {
    changed_regions(a, b).into_iter().reduce(|a, b| a.union(&b))
}

/// The separate areas that differ between two pictures of the same size.
fn changed_regions(a: &RgbImage, b: &RgbImage) -> Vec<Rect> {
    const TILE: usize = 16;
    if a.dimensions() != b.dimensions() {
        return vec![whole(b)];
    }
    let (w, h) = (b.width() as usize, b.height() as usize);
    let (a, b) = (a.as_raw(), b.as_raw());
    let mut tiles: Vec<Rect> = Vec::new();
    for ty in (0..h).step_by(TILE) {
        let bottom = (ty + TILE).min(h);
        // Most rows of tiles are the same, which comparing whole rows shows fast.
        if (ty..bottom).step_by(2).all(|y| a[y * w * 3..(y + 1) * w * 3] == b[y * w * 3..(y + 1) * w * 3]) {
            continue;
        }
        for tx in (0..w).step_by(TILE) {
            let right = (tx + TILE).min(w);
            let mut different = 0;
            for y in (ty..bottom).step_by(2) {
                for x in (tx..right).step_by(2) {
                    let i = (y * w + x) * 3;
                    different += usize::from((0..3).any(|c| a[i + c].abs_diff(b[i + c]) > 32));
                }
            }
            // One or two pixels are noise or a blinking caret.
            if different > 3 {
                let tile = Rect { x: tx as f32, y: ty as f32, w: (right - tx) as f32, h: (bottom - ty) as f32 };
                match tiles.last_mut() {
                    // Tiles side by side, or with a small gap, are one region.
                    Some(last) if last.y == tile.y && tile.x - last.right() <= 32.0 => *last = last.union(&tile),
                    _ => tiles.push(tile),
                }
            }
        }
    }
    join(tiles, 32.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(x: f32, y: f32, w: f32) -> Line {
        Line { rect: Rect { x, y, w, h: 30.0 }, vertical: false, glyphs: Vec::new(), printed: Vec::new(), confidence: 1.0 }
    }

    #[test]
    fn joins_wrapped_text_but_not_menus() {
        let text = [line(10.0, 0.0, 600.0), line(10.0, 50.0, 590.0), line(10.0, 100.0, 200.0)];
        assert_eq!(paragraphs(&text.iter().collect::<Vec<_>>(), &[0, 1, 2]), [[0, 1, 2]]);
        let menu = [line(10.0, 0.0, 60.0), line(10.0, 45.0, 60.0), line(10.0, 90.0, 90.0)];
        assert_eq!(paragraphs(&menu.iter().collect::<Vec<_>>(), &[0, 1, 2]).len(), 3);
    }

    /// Furigana for the first two characters of each of these lines, among
    /// other things. Returns the side and the room for each.
    fn placed(lines: &[Rect], others: &[Rect], vertical: bool, film: bool) -> Vec<(bool, f32)> {
        let style = Style { text: [0; 3], background: [255; 3], outline: None, plain: true };
        let mut marks: Vec<Mark> = lines
            .iter()
            .map(|r| {
                let kanji = if vertical { Rect { h: r.w * 2.0, ..*r } } else { Rect { w: r.h * 2.0, ..*r } };
                Mark { vertical, ..Mark::sample(kanji, "かんじ", style) }
            })
            .collect();
        let taken: Vec<Rect> = lines.iter().chain(others).copied().collect();
        let owners: Vec<usize> = (0..lines.len()).collect();
        let screen = Rect { x: 0.0, y: 0.0, w: 1000.0, h: 600.0 };
        find_room(&mut marks, &owners, &taken, &[false; 3][..lines.len()], &[film; 3][..lines.len()], screen);
        marks.iter().map(|m| (m.other_side, m.room)).collect()
    }

    #[test]
    fn furigana_go_where_there_is_room() {
        let row = |y: f32| Rect { x: 100.0, y, w: 500.0, h: 40.0 };
        let sides = |lines: &[Rect], others: &[Rect], film: bool| -> Vec<bool> {
            placed(lines, others, false, film).into_iter().map(|(side, _)| side).collect()
        };
        // Two lines of a subtitle: one above, one below.
        assert_eq!(placed(&[row(440.0), row(488.0)], &[], false, true), [(false, 440.0), (true, 72.0)]);
        // The same subtitle in another language is above, below, or on both sides.
        assert_eq!(sides(&[row(440.0)], &[row(392.0)], true), [true]);
        assert_eq!(sides(&[row(440.0)], &[row(488.0)], true), [false]);
        assert_eq!(placed(&[row(440.0)], &[row(392.0), row(486.0)], false, true), [(false, 8.0)]);
        // Text elsewhere in the row above is no reason to move.
        assert_eq!(sides(&[row(440.0)], &[Rect { x: 300.0, ..row(392.0) }], true), [false]);
        // On a page with narrow lines only the last one has an empty row.
        assert_eq!(sides(&[row(100.0), row(150.0), row(200.0)], &[], false), [false, false, true]);
        assert_eq!(sides(&[row(100.0), row(160.0), row(220.0)], &[], false), [false; 3]);
        // At the top of the window.
        assert_eq!(sides(&[row(2.0)], &[], false), [true]);
        // Columns, from right to left.
        let column = |x: f32| Rect { x, y: 50.0, w: 40.0, h: 400.0 };
        assert_eq!(placed(&[column(500.0), column(440.0)], &[column(545.0)], true, false), [(true, 20.0), (true, 440.0)]);
        assert_eq!(placed(&[column(500.0)], &[column(545.0)], true, false), [(true, 500.0)]);
    }

    #[test]
    fn notices_only_real_changes() {
        let before = RgbImage::new(200, 100);
        let mut after = before.clone();
        after.put_pixel(50, 50, image::Rgb([255; 3]));
        assert_eq!(changed_tiles(&before, &after), None);
        for x in 100..140 {
            for y in 40..60 {
                after.put_pixel(x, y, image::Rgb([255; 3]));
            }
        }
        let area = changed_tiles(&before, &after).unwrap();
        assert!(area.x <= 100.0 && area.right() >= 140.0 && area.w < 80.0);
    }

    /// A picture with a different pattern in every row.
    fn page(height: u32) -> RgbImage {
        RgbImage::from_fn(400, height, |x, y| {
            image::Rgb([((x + 3) * (y + 5) % 251) as u8, (y % 256) as u8, (y / 256) as u8])
        })
    }

    #[test]
    fn recognises_scrolling() {
        let long = page(700);
        let view = |top: u32| imageops::crop_imm(&long, 0, top, 400, 400).to_image();
        let found = scrolled(&view(100), &view(163), whole(&view(0)));
        assert_eq!(found, Some((0, 400, -63)));
        let found = scrolled(&view(200), &view(80), whole(&view(0)));
        assert_eq!(found, Some((0, 400, 120)));
        // Another page is not a scrolled one.
        let other = RgbImage::from_fn(400, 400, |x, y| image::Rgb([(x * y % 251) as u8; 3]));
        assert_eq!(scrolled(&view(0), &other, whole(&other)), None);
    }

    #[test]
    fn reads_speech_bubbles() {
        // Three columns; the page prints furigana over 伝説, 剣, 誰 and 抜.
        let bubble = image::load_from_memory(include_bytes!("../tests/data/bubble.png")).unwrap().into_rgb8();
        let mut reader = Reader::new().unwrap();
        reader.update(&bubble, "manga", |_| true).unwrap();
        assert_eq!(reader.marks.iter().map(|m| m.kana.as_str()).collect::<Vec<_>>(), [""; 0]);
        let words: Vec<&str> = reader.words.iter().map(|(_, w)| w.lemma.as_str()).collect();
        assert_eq!(words, ["伝説", "剣", "誰", "抜ける"]);
        assert!(reader.words[0].1.sentence.starts_with("伝説の剣は誰にも抜けないはずだった"));
    }
}

//! Reads the subtitles of a film ahead of time, in the background, so that
//! furigana for a line are ready when it appears.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use super::*;
use crate::subtitles::{self, Library, Timeline};

/// How far reading ahead has come.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Stage {
    #[default]
    Off,
    /// The window does not seem to have a film open.
    NoFilm,
    /// A share from 0 to 1.
    Reading(f32),
    Ready { name: String, lines: usize },
    /// The name of the film that has no Japanese subtitles we can read.
    NoSubtitles(String),
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct ReadAhead {
    pub stage: Stage,
    /// When reading began, and when it ended.
    pub started: Instant,
    pub ended: Option<Instant>,
}

impl Default for ReadAhead {
    fn default() -> Self {
        ReadAhead { stage: Stage::Off, started: Instant::now(), ended: None }
    }
}

/// How often to look whether another film is playing.
const CHECK: Duration = Duration::from_secs(3);

/// What decides which subtitles are wanted.
#[derive(Clone, PartialEq)]
struct Wanted {
    chosen: Option<PathBuf>,
    process: Option<u32>,
    title: String,
}

/// A file as it was when it was read.
type Source = (PathBuf, Option<SystemTime>);

enum Outcome {
    /// Still the same film as before.
    Same,
    NoFilm,
    Film(Source, Result<Option<(Library, String)>>),
}

struct Job {
    outcome: Receiver<Outcome>,
    stop: Arc<AtomicBool>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Ahead {
    wanted: Option<Wanted>,
    checked: Option<Instant>,
    source: Option<Source>,
    job: Option<Job>,
}

impl Ahead {
    /// Whether the window shows a film, as far as is known.
    pub fn has_film(&self) -> bool {
        self.source.is_some()
    }

    /// Starts and finishes reading as needed. Returns a new timeline to follow,
    /// or `Some(None)` when there is none any more.
    pub fn follow(
        &mut self,
        state: &Arc<Mutex<State>>,
        desktop: &Desktop,
        analyser: &Arc<Analyser>,
    ) -> Option<Option<Timeline>> {
        let (on, chosen) = {
            let state = lock(state);
            (state.settings.read_ahead, state.subtitle_file.clone())
        };
        if !on {
            self.wanted.as_ref()?;
            *self = Ahead::default();
            lock(state).read_ahead = ReadAhead::default();
            return Some(None);
        }
        if let Some(job) = &self.job {
            match job.outcome.try_recv() {
                Ok(outcome) => {
                    self.job = None;
                    return self.finish(state, outcome);
                }
                Err(TryRecvError::Disconnected) => self.job = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        let new_choice = self.wanted.as_ref().is_none_or(|w| w.chosen != chosen);
        if !new_choice && self.checked.is_some_and(|at| at.elapsed() < CHECK) {
            return None;
        }
        self.checked = Some(Instant::now());
        let wanted =
            Wanted { chosen, process: desktop.process(), title: desktop.title().unwrap_or_default() };
        // Asking which files are open again is only needed once nothing is being read.
        if self.job.is_some() && self.wanted.as_ref() == Some(&wanted) {
            return None;
        }
        self.wanted = Some(wanted.clone());
        let (sender, outcome) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        self.job = Some(Job { outcome, stop: stop.clone() });
        let (state, analyser, source) = (state.clone(), analyser.clone(), self.source.clone());
        thread::spawn(move || {
            // Nobody listens any more if another window was chosen meanwhile.
            let _ = sender.send(read(&wanted, source, &state, &analyser, &stop));
        });
        None
    }

    fn finish(&mut self, state: &Mutex<State>, outcome: Outcome) -> Option<Option<Timeline>> {
        let (stage, timeline) = match outcome {
            Outcome::Same => return None,
            Outcome::NoFilm => {
                self.source = None;
                (Stage::NoFilm, None)
            }
            Outcome::Film(source, result) => {
                let film = source.0.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.source = Some(source);
                match result {
                    Ok(Some((library, name))) => {
                        let stage = Stage::Ready { name, lines: library.cues.len() };
                        (stage, Some(Timeline::new(Arc::new(library))))
                    }
                    Ok(None) => (Stage::NoSubtitles(film), None),
                    Err(problem) => (Stage::Failed(format!("{problem:#}")), None),
                }
            }
        };
        let mut state = lock(state);
        state.read_ahead.stage = stage;
        state.read_ahead.ended = Some(Instant::now());
        Some(timeline)
    }
}

fn read(
    wanted: &Wanted,
    before: Option<Source>,
    state: &Mutex<State>,
    analyser: &Analyser,
    stop: &AtomicBool,
) -> Outcome {
    let Some(path) = wanted.chosen.clone().or_else(|| subtitles::playing(wanted.process, &wanted.title)) else {
        return if before.is_none() && lock(state).read_ahead.stage == Stage::NoFilm {
            Outcome::Same
        } else {
            Outcome::NoFilm
        };
    };
    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let source = (path, modified);
    if before.as_ref() == Some(&source) {
        return Outcome::Same;
    }
    let report = |stage: Stage, started: bool| {
        let mut state = lock(state);
        // A newer search may already have taken over.
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        if started {
            state.read_ahead = ReadAhead { stage, started: Instant::now(), ended: None };
        } else {
            state.read_ahead.stage = stage;
        }
        true
    };
    report(Stage::Reading(0.0), true);
    let result = subtitles::load(&source.0, analyser, |share| report(Stage::Reading(share), false));
    Outcome::Film(source, result)
}

//! Shows furigana over kanji in any window, logs the words and exports them to Anki.

pub mod anki;
pub mod app;
pub mod capture;
pub mod colour;
pub mod dict;
pub mod engine;
pub mod fonts;
pub mod hotkey;
pub mod ink;
#[cfg(windows)]
pub mod firewall;
pub mod lists;
mod live;
pub mod ocr;
pub mod overlay;
pub mod phone;
#[cfg(windows)]
mod plain;
pub mod store;
pub mod subtitles;
pub mod text;

/// The version and build number, as shown in the app and in package names.
pub const VERSION: &str = concat!(env!("FURIGANA_VERSION"), " (build ", env!("FURIGANA_BUILD"), ")");

//! Finds system fonts for Japanese, Korean and Vietnamese. Only a small kana
//! font is bundled, so furigana works even where no Japanese font is installed.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{FontData, FontDefinitions, FontFamily, FontTweak};

static KANA: &[u8] = include_bytes!("../assets/kana.otf");

/// Font family used for furigana.
pub fn furigana() -> FontFamily {
    FontFamily::Name("furigana".into())
}

/// File names to look for, best first.
struct Wanted {
    name: &'static str,
    files: &'static [&'static str],
}

const LATIN: Wanted = Wanted {
    // egui's own font lacks some Vietnamese letters.
    name: "latin",
    files: &["segoeui.ttf", "Arial.ttf", "NotoSans-Regular.ttf", "DejaVuSans.ttf", "LiberationSans-Regular.ttf"],
};
const JAPANESE: Wanted = Wanted {
    name: "japanese",
    files: &[
        "YuGothM.ttc",
        "meiryo.ttc",
        "msgothic.ttc",
        "Hiragino Sans GB.ttc",
        "ヒラギノ角ゴシック W4.ttc",
        "ヒラギノ角ゴシック W3.ttc",
        "NotoSansCJK-Regular.ttc",
        "NotoSansCJKjp-Regular.otf",
        "NotoSansJP-Regular.otf",
        "NotoSansJP-Regular.ttf",
        "SourceHanSans-Regular.ttc",
        "ipagp.ttf",
        "ipag.ttf",
        "TakaoPGothic.ttf",
        "VL-Gothic-Regular.ttf",
        "DroidSansFallbackFull.ttf",
    ],
};
const KOREAN: Wanted = Wanted {
    name: "korean",
    files: &[
        "malgun.ttf",
        "AppleSDGothicNeo.ttc",
        "NotoSansCJK-Regular.ttc",
        "NotoSansKR-Regular.otf",
        "NotoSansKR-Regular.ttf",
        "NanumGothic.ttf",
        "UnDotum.ttf",
    ],
};

fn folders() -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        let windows = std::env::var_os("WINDIR").map_or_else(|| "C:\\Windows".into(), PathBuf::from);
        folders.push(windows.join("Fonts"));
    } else if cfg!(target_os = "macos") {
        folders.extend(["/System/Library/Fonts", "/System/Library/Fonts/Supplemental", "/Library/Fonts"].map(Into::into));
    } else {
        folders.extend(["/usr/share/fonts", "/usr/local/share/fonts", "/run/current-system/sw/share/X11/fonts"].map(Into::into));
        if let Some(home) = std::env::var_os("HOME") {
            folders.push(Path::new(&home).join(".local/share/fonts"));
            folders.push(Path::new(&home).join(".fonts"));
        }
    }
    folders
}

fn collect(folder: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    let Ok(items) = std::fs::read_dir(folder) else { return };
    for path in items.flatten().map(|item| item.path()) {
        if path.is_dir() {
            if depth > 0 {
                collect(&path, depth - 1, found);
            }
        } else {
            found.push(path);
        }
    }
}

/// Maps the font file into memory, so only the glyphs in use take up RAM.
fn open(path: &Path) -> Option<FontData> {
    let file = File::open(path).ok()?;
    // SAFETY: system font files are not modified while programs run; the map
    // lives as long as the program.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    Some(FontData::from_static(Box::leak(Box::new(map))))
}

/// Returns the fonts and whether one with kanji was found.
pub fn load() -> (FontDefinitions, bool) {
    let mut files = Vec::new();
    for folder in folders() {
        collect(&folder, 4, &mut files);
    }
    let find = |wanted: &Wanted| {
        wanted.files.iter().find_map(|name| {
            let matches = |p: &&PathBuf| p.file_name().is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(name));
            files.iter().find(matches).and_then(|path| open(path))
        })
    };

    let mut fonts = FontDefinitions::default();
    let mut order = Vec::new();
    let mut has_kanji = false;
    for wanted in [LATIN, JAPANESE, KOREAN] {
        if let Some(font) = find(&wanted) {
            has_kanji |= wanted.name == JAPANESE.name;
            fonts.font_data.insert(wanted.name.into(), Arc::new(font));
            order.push(wanted.name.to_string());
        }
    }
    let kana = FontData::from_static(KANA).tweak(FontTweak::default());
    fonts.font_data.insert("kana".into(), Arc::new(kana));
    order.push("kana".into());
    let proportional = fonts.families.entry(FontFamily::Proportional).or_default();
    order.append(proportional);
    *proportional = order;
    fonts.families.insert(furigana(), vec!["kana".into()]);
    (fonts, has_kanji)
}

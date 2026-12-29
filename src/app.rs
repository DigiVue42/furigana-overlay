//! The main window: choose what to read, and look through the word log.

use std::path::PathBuf;

use anyhow::Result;
use eframe::egui::{
    self, Align, Button, CentralPanel, Color32, ComboBox, CornerRadius, FontId, Frame, Layout, Margin, Panel,
    RichText, ScrollArea, Sense, Slider, Stroke, TextEdit, Ui, Vec2, pos2, vec2,
};

use crate::capture::WindowInfo;
use crate::colour::{Rgb, Style};
use crate::engine::{Engine, Stage, State, Status};
use crate::fonts;
use crate::hotkey::{self, Pressed, ToggleKey};
use crate::lists::{Lists, Show, WordRow};
use crate::live::{self, Live};
use crate::overlay;
use crate::phone::Phone;
use crate::store::{self, Languages, Settings};
use crate::subtitles;
use crate::text::align;

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Live,
    Words,
    Kanji,
    Settings,
}

#[derive(Clone, Copy, PartialEq)]
enum Section {
    General,
    Translations,
    Appearance,
    Subtitles,
    Phone,
    Data,
}

enum Notice {
    Exported { path: PathBuf, count: usize },
    Problem(String),
}

pub struct App {
    engine: Engine,
    lists: Lists,
    live: Live,
    phone: Phone,
    /// Which of this computer's network addresses the link uses.
    phone_address: usize,
    /// What came of changing the firewall.
    #[cfg(windows)]
    firewall: std::sync::Arc<std::sync::Mutex<String>>,
    tab: Tab,
    section: Section,
    show: Show,
    search: String,
    notice: Option<Notice>,
    has_kanji_font: bool,
    /// Asks once more before the word log is cleared.
    confirm_clear: bool,
    toggle_key: ToggleKey,
    /// Set while Settings waits for a key to be pressed.
    choosing_key: bool,
    /// The data folder as it is being typed.
    folder: String,
    /// The subtitle file as it is being typed.
    subtitles: String,
    /// What came of the last change to the key or the folder.
    key_note: String,
    folder_note: String,
    /// Another copy's known words, as the place is being typed, and what came
    /// of the import.
    import: String,
    import_note: String,
}

const ROW: f32 = 62.0;
/// The width of the buttons beside the search field.
const FILTERS: f32 = 240.0;
const HEADING: f32 = 32.0;
/// Size of the Known button; the one beside it is a square as high as this.
const BUTTON: Vec2 = vec2(72.0, 30.0);

pub struct Palette {
    pub accent: Color32,
    pub muted: Color32,
    pub line: Color32,
    pub page: Color32,
}

pub fn palette(ui: &Ui) -> Palette {
    if ui.visuals().dark_mode {
        Palette {
            accent: Color32::from_rgb(240, 147, 124),
            muted: Color32::from_rgb(158, 162, 176),
            line: Color32::from_rgb(56, 59, 70),
            page: Color32::from_rgb(30, 32, 39),
        }
    } else {
        Palette {
            accent: Color32::from_rgb(179, 64, 42),
            muted: Color32::from_rgb(98, 104, 120),
            line: Color32::from_rgb(226, 224, 216),
            page: Color32::from_rgb(251, 250, 247),
        }
    }
}

fn set_up_style(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = vec2(8.0, 6.0);
        style.spacing.button_padding = vec2(12.0, 6.0);
        style.spacing.interact_size.y = 30.0;
        for font in style.text_styles.values_mut() {
            font.size = font.size.max(13.0) + 1.0;
        }
        let dark = style.visuals.dark_mode;
        let page = if dark { Color32::from_rgb(30, 32, 39) } else { Color32::from_rgb(251, 250, 247) };
        style.visuals.panel_fill = page;
        style.visuals.window_fill = page;
        style.visuals.override_text_color =
            Some(if dark { Color32::from_rgb(232, 230, 224) } else { Color32::from_rgb(31, 36, 48) });
        let outline = if dark { Color32::from_rgb(112, 117, 134) } else { Color32::from_rgb(168, 168, 164) };
        let field = if dark { Color32::from_rgb(44, 47, 57) } else { Color32::from_rgb(240, 238, 231) };
        style.visuals.widgets.inactive.bg_fill = field;
        style.visuals.widgets.inactive.weak_bg_fill = field;
        style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, outline);
        style.visuals.text_edit_bg_color = Some(field);
        style.visuals.selection.bg_fill = if dark { Color32::from_rgb(122, 58, 44) } else { Color32::from_rgb(244, 214, 205) };
        style.visuals.selection.stroke.color =
            if dark { Color32::from_rgb(255, 226, 218) } else { Color32::from_rgb(120, 38, 22) };
        for state in [
            &mut style.visuals.widgets.inactive,
            &mut style.visuals.widgets.hovered,
            &mut style.visuals.widgets.active,
            &mut style.visuals.widgets.open,
            &mut style.visuals.widgets.noninteractive,
        ] {
            state.corner_radius = CornerRadius::same(6);
        }
    });
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> App {
        let (definitions, has_kanji_font) = fonts::load();
        cc.egui_ctx.set_fonts(definitions);
        set_up_style(&cc.egui_ctx);
        let ctx = cc.egui_ctx.clone();
        let engine = Engine::start(State::load(), move || overlay::refresh(&ctx));
        let (switch, ctx) = (engine.clone(), cc.egui_ctx.clone());
        let mut toggle_key = ToggleKey::new(move || {
            switch.toggle();
            overlay::refresh(&ctx);
        });
        let key = engine.state().settings.toggle_key.clone();
        let key_note = toggle_key.set(key.as_deref()).map_or_else(|p| format!("{p:#}"), |()| String::new());
        App {
            phone: Phone::start(engine.clone()),
            phone_address: 0,
            #[cfg(windows)]
            firewall: Default::default(),
            engine,
            lists: Lists::default(),
            live: Live::default(),
            tab: Tab::Live,
            section: Section::General,
            show: Show::Learning,
            search: String::new(),
            notice: None,
            has_kanji_font,
            confirm_clear: false,
            toggle_key,
            choosing_key: false,
            folder: store::data_dir().display().to_string(),
            subtitles: String::new(),
            key_note,
            folder_note: String::new(),
            import: String::new(),
            import_note: String::new(),
        }
    }

    /// Shows a problem with saving, if there was one.
    fn report(&mut self, result: Result<()>) {
        if let Err(problem) = result {
            self.notice = Some(Notice::Problem(format!("{problem:#}")));
        }
    }

    fn export(&mut self) {
        self.notice = Some(match self.engine.export(&mut self.lists.dictionary) {
            Ok((path, count)) => Notice::Exported { path, count },
            Err(problem) => Notice::Problem(format!("The deck could not be saved: {problem:#}")),
        });
    }

    fn header(&mut self, ui: &mut Ui) {
        let colours = palette(ui);
        let (windows, target, failed, enabled, (text, important)) = {
            let state = self.engine.state();
            let failed = matches!(state.status, Status::Failed(_));
            (state.windows.clone(), state.target.clone(), failed, state.enabled, state.summary())
        };
        // The buttons take their place first; the list gets what is left.
        let line = vec2(ui.available_width(), 30.0);
        ui.allocate_ui_with_layout(line, Layout::right_to_left(Align::Center), |ui| {
            ui.add_enabled_ui(target.is_some(), |ui| {
                if ui.add(Button::new("Stop").min_size(vec2(64.0, 30.0))).clicked() {
                    self.engine.watch(None);
                }
                let label = if enabled { "Hide furigana" } else { "Show furigana" };
                if ui.add(Button::new(label).min_size(vec2(124.0, 30.0))).clicked() {
                    self.engine.toggle();
                }
            });
            let label = target.as_ref().map_or("Choose a window to read…", |t| t.title.as_str());
            let mut chosen: Option<WindowInfo> = None;
            let menu = ComboBox::from_id_salt("window")
                .width(ui.available_width())
                .truncate()
                .selected_text(label)
                .show_ui(ui, |ui| {
                    if windows.is_empty() {
                        ui.label(RichText::new("No other windows are open").color(colours.muted));
                    }
                    for window in &windows {
                        let selected = target.as_ref().is_some_and(|t| t.id == window.id);
                        if ui.selectable_label(selected, &window.title).clicked() {
                            chosen = Some(window.clone());
                        }
                    }
                });
            if menu.response.clicked() {
                self.engine.list_windows();
            }
            if chosen.is_some() {
                self.live.restart();
                self.engine.watch(chosen);
            }
        });
        let colour = if important { colours.accent } else { colours.muted };
        ui.label(RichText::new(text).color(colour).size(13.0));
        if cfg!(target_os = "macos") && failed {
            ui.label("Allow Screen Recording for this app in System Settings, under Privacy & Security.");
        }
        if !self.has_kanji_font {
            ui.label("Install a Japanese font, such as Noto Sans CJK, to see kanji in this window.");
        }
    }

    fn is_list(&self) -> bool {
        matches!(self.tab, Tab::Words | Tab::Kanji)
    }

    fn tabs(&mut self, ui: &mut Ui) {
        let mut beside = false;
        ui.horizontal(|ui| {
            for (tab, name) in [(Tab::Live, "Live"), (Tab::Words, "Words"), (Tab::Kanji, "Kanji"), (Tab::Settings, "Settings")] {
                ui.selectable_value(&mut self.tab, tab, name);
            }
            // Beside the tabs if they fit there, otherwise on a row of their own.
            let search = ui.available_width() - FILTERS;
            beside = search >= 70.0;
            if self.is_list() && beside {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.filters(ui, search.min(120.0)));
            }
        });
        if self.is_list() && !beside {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.filters(ui, 120.0));
            });
        }
    }

    fn filters(&mut self, ui: &mut Ui, search: f32) {
        ui.add(TextEdit::singleline(&mut self.search).hint_text("Search").desired_width(search));
        for (show, name) in [(Show::All, "All"), (Show::Known, "Known"), (Show::Learning, "Learning")] {
            ui.selectable_value(&mut self.show, show, name);
        }
    }

    fn footer(&mut self, ui: &mut Ui) {
        let colours = palette(ui);
        let (count, started) = {
            let state = self.engine.state();
            (state.learning().len(), state.session.started)
        };
        match &self.notice {
            Some(Notice::Exported { path, count }) => {
                let cards = if *count == 1 { "1 card".into() } else { format!("{count} cards") };
                let path = path.clone();
                ui.horizontal(|ui| {
                    ui.label(format!("Saved {cards}."));
                    if ui.link("Open in Anki").clicked()
                        && let Err(problem) = open::that_detached(&path)
                    {
                        self.notice = Some(Notice::Problem(format!("Anki could not be opened: {problem}")));
                    }
                    if ui.link("Show folder").clicked()
                        && let Some(folder) = path.parent()
                    {
                        let _ = open::that_detached(folder);
                    }
                });
                ui.label(RichText::new(path.display().to_string()).color(colours.muted).size(12.0));
            }
            Some(Notice::Problem(problem)) => {
                ui.label(RichText::new(problem).color(colours.accent));
            }
            None => {}
        }
        ui.horizontal(|ui| {
            self.confirm_clear &= self.is_list();
            let words = if count == 1 { "1 word to learn".into() } else { format!("{count} words to learn") };
            ui.label(words);
            if !self.confirm_clear && (!self.is_list() || ui.available_width() > 330.0) {
                ui.label(RichText::new(format!("since {}", store::date(started))).color(colours.muted));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let export = Button::new(RichText::new("Export to Anki").color(Color32::WHITE))
                    .fill(Color32::from_rgb(179, 64, 42));
                if ui.add_enabled(count > 0, export).clicked() {
                    self.export();
                }
                if self.confirm_clear {
                    if ui.button("Cancel").clicked() {
                        self.confirm_clear = false;
                    }
                    if ui.button(RichText::new("Clear words and kanji").color(colours.accent)).clicked() {
                        self.confirm_clear = false;
                        self.notice = None;
                        let cleared = self.engine.clear_log();
                        self.report(cleared);
                    }
                } else if self.is_list()
                    && ui
                        .add_enabled(count > 0, Button::new("Clear all"))
                        .on_hover_text("Empties the Words and Kanji lists. What you marked as known stays.")
                        .clicked()
                {
                    self.confirm_clear = true;
                }
            });
        });
    }

    fn words(&mut self, ui: &mut Ui) {
        let (session, known, settings) = {
            let state = self.engine.state();
            (state.session.clone(), state.known.clone(), state.settings.clone())
        };
        let rows = self.lists.words(&session, &known, self.show, &self.search);
        if rows.is_empty() {
            return self.empty(ui, "Words with kanji are listed here as they are read.");
        }
        let mut change = None;
        let mut remove = None;
        // The latest words come first, under a heading of their own.
        let recent = settings.recent.min(rows.len());
        let top = |i: usize| HEADING + ROW * i as f32 + if i >= recent && rows.len() > recent { HEADING } else { 0.0 };
        ScrollArea::vertical().auto_shrink(false).show_viewport(ui, |ui, visible| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.set_height(top(rows.len()));
            let page = ui.max_rect();
            let at = |y: f32, height: f32| {
                egui::Rect::from_min_size(page.min + vec2(0.0, y), vec2(page.width(), height))
            };
            heading(ui, at(0.0, HEADING), &format!("Most recent {recent}"));
            if rows.len() > recent {
                heading(ui, at(top(recent) - HEADING, HEADING), "Earlier");
            }
            // Only rows that can be seen are drawn; a log can be thousands long.
            for (i, WordRow { entry, known, by_kanji, logged }) in rows.iter().enumerate() {
                if top(i) + ROW < visible.top() || top(i) > visible.bottom() {
                    continue;
                }
                let ui = &mut ui.new_child(egui::UiBuilder::new().id_salt(i).max_rect(at(top(i), ROW)));
                let lines = self.lists.word_lines(entry, &settings);
                let action = row(ui, *known, *by_kanji, &entry.sentence, *logged, |ui, width| {
                    ruby_word(ui, &entry.lemma, &entry.reading, width);
                }, &lines);
                match action {
                    Some(Action::Toggle) => change = Some((entry.key(), !known)),
                    Some(Action::Remove) => remove = Some(entry.key()),
                    None => {}
                }
            }
        });
        if let Some((key, now_known)) = change {
            let saved = self.engine.change_known(|known| {
                if now_known { known.words.insert(key) } else { known.words.remove(&key) };
            });
            self.report(saved);
        }
        if let Some(key) = remove {
            let saved = self.engine.remove_word(&key);
            self.report(saved);
        }
    }

    fn kanji(&mut self, ui: &mut Ui) {
        let (session, known, settings) = {
            let state = self.engine.state();
            (state.session.clone(), state.known.clone(), state.settings.clone())
        };
        let rows = self.lists.kanji(&session, &known, self.show, &self.search);
        if rows.is_empty() {
            return self.empty(ui, "Each kanji from the words you read is listed here.");
        }
        let mut change = None;
        ScrollArea::vertical().auto_shrink(false).show_rows(ui, ROW, rows.len(), |ui, range| {
            for found in &rows[range] {
                let lines = self.lists.kanji_lines(found, &settings);
                let action = row(ui, found.known, false, "", false, |ui, _| {
                    ui.label(RichText::new(found.kanji.to_string()).size(34.0));
                }, &lines);
                if matches!(action, Some(Action::Toggle)) {
                    change = Some((found.kanji, !found.known));
                }
            }
        });
        if let Some((c, now_known)) = change {
            let saved = self.engine.change_known(|known| {
                if now_known { known.kanji.insert(c) } else { known.kanji.remove(&c) };
            });
            self.report(saved);
        }
    }

    fn empty(&self, ui: &mut Ui, first_time: &str) {
        let searching = !self.search.trim().is_empty() || self.show != Show::Learning;
        ui.add_space(48.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(if searching { "Nothing matches." } else { first_time }).color(palette(ui).muted));
        });
    }

    fn settings(&mut self, ui: &mut Ui) {
        let before = self.engine.state().settings.clone();
        let mut s = before.clone();
        let mut moved = false;
        ui.horizontal_wrapped(|ui| {
            for (section, name) in [
                (Section::General, "General"),
                (Section::Translations, "Translations"),
                (Section::Appearance, "Appearance"),
                (Section::Subtitles, "Subtitles"),
                (Section::Phone, "Phone"),
                (Section::Data, "Data"),
            ] {
                ui.selectable_value(&mut self.section, section, name);
            }
        });
        ui.separator();
        ScrollArea::vertical().id_salt(self.section as u8).auto_shrink(false).show(ui, |ui| match self.section {
            Section::General => self.general(ui, &mut s),
            Section::Translations => translations(ui, &mut s),
            Section::Appearance => appearance(ui, &mut s),
            Section::Subtitles => self.subtitle_settings(ui, &mut s),
            Section::Phone => self.phone_settings(ui),
            Section::Data => self.data(ui, &mut moved),
        });
        if moved {
            // The settings now come from the other folder.
            return;
        }
        if s != before {
            let saved = self.engine.change_settings(s);
            self.report(saved);
        }
    }
}

impl App {
    fn general(&mut self, ui: &mut Ui, s: &mut Settings) {
        ui.strong("Key to show or hide furigana");
        self.key_setting(ui, &mut s.toggle_key);
        ui.add_space(14.0);
        ui.strong("Word list");
        ui.horizontal(|ui| {
            ui.label("Most recent words at the top");
            ui.add(Slider::new(&mut s.recent, store::RECENT));
        });
        ui.add_space(14.0);
        ui.strong("Anki deck name");
        ui.add(TextEdit::singleline(&mut s.deck).desired_width(320.0));
        note(ui, "Two colons put a deck inside another one.");
        if let Some(delay) = self.engine.state().delay {
            ui.add_space(14.0);
            note(ui, format!("Last update: furigana appeared {:.2} s after the change.", delay.as_secs_f32()));
        }
    }

    fn data(&mut self, ui: &mut Ui, moved: &mut bool) {
        ui.strong("Data folder");
        self.folder_setting(ui, moved);
        ui.add_space(14.0);
        ui.strong("Known words");
        self.known_words(ui);
        ui.add_space(14.0);
        ui.strong("Anki decks are saved in");
        let export = store::export_dir();
        if ui.link(export.display().to_string()).clicked() {
            let _ = open::that_detached(&export);
        }
        ui.add_space(14.0);
        ui.strong("About");
        ui.label(format!("Furigana Overlay {}", crate::VERSION));
        note(ui, "Everything is read and stored on this computer.");
        ui.collapsing("Sources and licenses", |ui| ui.label(include_str!("../assets/CREDITS.txt")));
    }

    fn subtitle_settings(&mut self, ui: &mut Ui, s: &mut Settings) {
        ui.checkbox(&mut s.read_ahead, "Read a media player's subtitles ahead");
        note(
            ui,
            "The furigana for a subtitle are then ready before it appears. A small dot in the bottom right corner of the \
             player goes from red to yellow to green while the subtitles are read, and then disappears.",
        );
        if !s.read_ahead {
            return;
        }
        ui.add_space(14.0);
        ui.strong("This window");
        let (stage, watching, chosen) = {
            let state = self.engine.state();
            (state.read_ahead.stage.clone(), state.target.is_some(), state.subtitle_file.clone())
        };
        if !watching {
            ui.label("Choose the window of a media player first.");
            return;
        }
        ui.label(match stage {
            Stage::Off => "Looking for the video…".into(),
            Stage::NoFilm => "No video file was found for this window. Subtitles can still be chosen below.".into(),
            Stage::Reading(share) => format!("Reading the subtitles, {:.0}%", share * 100.0),
            Stage::Ready { name, lines } => format!("{lines} subtitles were read from {name}."),
            Stage::NoSubtitles(film) => format!("No Japanese text subtitles were found for {film}."),
            Stage::Failed(problem) => format!("The subtitles could not be read: {problem}"),
        });
        ui.add_space(14.0);
        ui.strong("Subtitle file");
        let mut wanted = None;
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 200.0).max(160.0);
            let field = ui.add(
                TextEdit::singleline(&mut self.subtitles)
                    .hint_text("Found by itself for most players")
                    .desired_width(width),
            );
            let typed = PathBuf::from(self.subtitles.trim().trim_matches('"'));
            let edited = typed.as_os_str() != chosen.as_deref().map_or("".as_ref(), |p| p.as_os_str());
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if edited && (ui.button("Use this file").clicked() || entered) {
                wanted = Some((!typed.as_os_str().is_empty()).then_some(typed));
            }
            #[cfg(any(windows, target_os = "macos"))]
            if !edited && ui.button("Browse…").clicked() {
                let kinds = ["srt", "ass", "ssa", "vtt", "mkv", "webm"];
                wanted = rfd::FileDialog::new().add_filter("Subtitles", &kinds).pick_file().map(Some);
            }
            if chosen.is_some() && ui.button("Remove").clicked() {
                wanted = Some(None);
            }
        });
        note(
            ui,
            "For videos in a web browser, or if the wrong subtitles were found, choose an srt, ass or vtt file here, or \
             drop it anywhere on this window.",
        );
        if let Some(file) = wanted {
            self.choose_subtitles(file);
        }
    }

    fn phone_settings(&mut self, ui: &mut Ui) {
        let mut on = self.phone.is_on();
        if ui.checkbox(&mut on, "Let my phone connect to this app").changed() {
            self.phone.switch(on);
        }
        note(
            ui,
            "The phone shows the text on screen with furigana, the word lists and the settings in its web browser. \
             It must be on the same network as this computer, and this app must stay open.",
        );
        if let Some(problem) = self.phone.problem() {
            ui.label(RichText::new(problem).color(palette(ui).accent));
        }
        let addresses = self.phone.addresses();
        if !self.phone.is_running() {
            return;
        }
        if addresses.is_empty() {
            ui.add_space(14.0);
            ui.label("This computer is not connected to a home or office network.");
            return;
        }
        self.phone_address = self.phone_address.min(addresses.len() - 1);
        let link = self.phone.link(addresses[self.phone_address].0);
        ui.add_space(14.0);
        ui.horizontal_top(|ui| {
            qr_code(ui, &link);
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.strong("1. Open this private link on the phone");
                note(ui, "Point the phone's camera at the code, or type the whole link.");
                note(ui, "If the browser says the link is not secure, choose Continue.");
                ui.add(egui::Label::new(RichText::new(&link).monospace().size(13.0)).wrap());
                ui.horizontal(|ui| {
                    if ui.button("Copy link").clicked() {
                        ui.ctx().copy_text(link.clone());
                    }
                    if addresses.len() > 1 {
                        ComboBox::from_id_salt("address")
                            .selected_text(&addresses[self.phone_address].1)
                            .show_ui(ui, |ui| {
                                for (i, (ip, name)) in addresses.iter().enumerate() {
                                    ui.selectable_value(&mut self.phone_address, i, format!("{name} ({ip})"));
                                }
                            });
                    }
                });
                ui.add_space(10.0);
                ui.strong("2. Enter this passkey there");
                ui.horizontal(|ui| {
                    ui.label(RichText::new(self.phone.passkey()).monospace().size(30.0).color(palette(ui).accent));
                    if ui
                        .button("New passkey")
                        .on_hover_text("Also disconnects every phone, until the new passkey is entered there")
                        .clicked()
                    {
                        self.phone.new_passkey();
                    }
                });
            });
        });
        ui.add_space(14.0);
        ui.strong("Connected phones");
        let devices = self.phone.devices();
        if devices.is_empty() {
            note(
                ui,
                if self.phone.was_reached() {
                    "A device got through to this app. Enter the passkey there."
                } else {
                    "No phone has got through to this app yet."
                },
            );
        }
        for device in devices {
            ui.horizontal(|ui| {
                ui.label(&device.name);
                note(ui, format!("since {}", store::date(device.since)));
                if ui.button("Disconnect").clicked() {
                    self.phone.disconnect(&device.token);
                }
            });
        }
        if !self.phone.was_reached() {
            self.phone_help(ui);
        }
        ui.add_space(14.0);
        ui.strong("What phones may see");
        let mut picture = self.phone.shares_picture();
        if ui.checkbox(&mut picture, "Also show a live picture of the chosen window").changed() {
            self.phone.share_picture(picture);
        }
        note(
            ui,
            "Phones can't choose another window or see which windows are open. The connection is not encrypted, \
             so use it on a network you trust.",
        );
    }

    /// What to do while no phone gets through.
    fn phone_help(&mut self, ui: &mut Ui) {
        ui.add_space(14.0);
        ui.strong("If the link does not load");
        note(ui, "Connect the phone to the same Wi-Fi as this computer, not a guest network, and switch off any VPN on both.");
        #[cfg(windows)]
        {
            note(ui, "Windows Firewall may be keeping the phone out. This lets in devices on your own network, for this app only.");
            if ui.button("Allow in Windows Firewall").clicked() {
                let (answer, refresh) = (self.firewall.clone(), ui.ctx().clone());
                std::thread::spawn(move || {
                    let note = match crate::firewall::allow() {
                        Ok(()) => "Done. Open the link on the phone again.".to_string(),
                        Err(problem) => format!("The firewall was not changed: {problem}"),
                    };
                    *answer.lock().unwrap_or_else(|p| p.into_inner()) = note;
                    refresh.request_repaint();
                });
            }
            let answer = self.firewall.lock().unwrap_or_else(|p| p.into_inner()).clone();
            if !answer.is_empty() {
                note(ui, answer);
            }
        }
    }

    fn choose_subtitles(&mut self, file: Option<PathBuf>) {
        self.subtitles = file.as_ref().map(|f| f.display().to_string()).unwrap_or_default();
        self.engine.state().subtitle_file = file;
    }

    /// Takes subtitles, pictures and known words that are dropped on the window.
    fn dropped_files(&mut self, ui: &Ui) {
        let files: Vec<PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if let Some(file) = files.iter().find(|f| f.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))) {
            self.import_known(file);
            (self.tab, self.section) = (Tab::Settings, Section::Data);
        } else if let Some(file) = files.iter().find(|f| live::is_picture(f)) {
            self.live.open(file.clone(), &self.engine);
            self.tab = Tab::Live;
        } else if let Some(file) = files.into_iter().find(|f| subtitles::is_subtitle(f) || subtitles::is_film(f))
            && self.engine.state().target.is_some()
        {
            self.choose_subtitles(Some(file));
            (self.tab, self.section) = (Tab::Settings, Section::Subtitles);
        }
    }

    fn key_setting(&mut self, ui: &mut Ui, key: &mut Option<String>) {
        if self.choosing_key {
            match ui.input(hotkey::pressed) {
                Pressed::Nothing => {}
                Pressed::Cancelled => self.choosing_key = false,
                Pressed::NeedsModifier => {
                    self.key_note = "Hold Ctrl or Alt with that key, or use a function key such as F8.".into();
                }
                Pressed::Combination(new) => {
                    self.choosing_key = false;
                    match self.toggle_key.set(Some(&new)) {
                        Ok(()) => {
                            self.key_note.clear();
                            *key = Some(new);
                        }
                        Err(problem) => self.key_note = format!("{problem:#}"),
                    }
                }
            }
        }
        ui.horizontal(|ui| {
            if self.choosing_key {
                ui.label("Press the keys now, or Esc to cancel.");
                return;
            }
            ui.label(key.as_deref().map_or("None".into(), hotkey::label));
            if ui.button(if key.is_some() { "Change" } else { "Set a key" }).clicked() {
                self.choosing_key = true;
                self.key_note.clear();
            }
            if key.is_some() && ui.button("Remove").clicked() {
                *key = None;
                self.key_note = self.toggle_key.set(None).map_or_else(|p| format!("{p:#}"), |()| String::new());
            }
        });
        if !self.key_note.is_empty() {
            ui.label(RichText::new(&self.key_note).color(palette(ui).accent).size(13.0));
        }
    }

    fn folder_setting(&mut self, ui: &mut Ui, moved: &mut bool) {
        let mut wanted = None;
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 200.0).max(160.0);
            let field = ui.add(TextEdit::singleline(&mut self.folder).desired_width(width));
            let edited = store::data_dir() != *self.folder.trim();
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if edited {
                if ui.button("Use this folder").clicked() || entered {
                    wanted = Some(PathBuf::from(self.folder.trim()));
                }
                return;
            }
            #[cfg(any(windows, target_os = "macos"))]
            if ui.button("Browse…").clicked() {
                wanted = rfd::FileDialog::new().set_directory(store::data_dir()).pick_folder();
            }
            if ui.button("Open").clicked() {
                let _ = std::fs::create_dir_all(store::data_dir());
                let _ = open::that_detached(store::data_dir());
            }
        });
        let standard = store::default_data_dir();
        if store::data_dir() != standard && ui.link("Go back to the app's own data folder").clicked() {
            wanted = Some(standard);
        }
        if let Some(folder) = wanted {
            match store::move_data(&folder) {
                Ok(had_data) => {
                    self.reload();
                    *moved = true;
                    self.folder_note = if had_data {
                        "Now using the data that was already in this folder.".into()
                    } else {
                        "Your data was copied here. The old folder was left as it was.".into()
                    };
                }
                Err(problem) => self.folder_note = format!("The folder was not changed: {problem:#}"),
            }
        }
        if !self.folder_note.is_empty() {
            ui.label(RichText::new(&self.folder_note).color(palette(ui).muted).size(13.0));
        }
    }

    /// Takes over known words from another copy of the app, or saves them for one.
    fn known_words(&mut self, ui: &mut Ui) {
        let count = {
            let state = self.engine.state();
            (state.known.words.len(), state.known.kanji.len())
        };
        ui.label(format!("{} and {} are marked as known.", counted(count.0, "word", "words"), counted(count.1, "kanji", "kanji")));
        let mut wanted = None;
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 200.0).max(160.0);
            let field = ui.add(
                TextEdit::singleline(&mut self.import)
                    .hint_text("Folder of the other copy, or its known.json")
                    .desired_width(width),
            );
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let typed = self.import.trim().trim_matches('"');
            if !typed.is_empty() && (ui.button("Import").clicked() || entered) {
                wanted = Some(PathBuf::from(typed));
            }
            #[cfg(any(windows, target_os = "macos"))]
            if typed.is_empty() && ui.button("Import…").clicked() {
                wanted = rfd::FileDialog::new().add_filter("Known words (known.json)", &["json"]).pick_file();
            }
        });
        note(
            ui,
            "Adds the known words and kanji of another copy of Furigana Overlay to yours. Choose known.json in the data \
             folder of the other copy, or drop it on this window. Nothing you already know is removed.",
        );
        if let Some(place) = wanted {
            self.import_known(&place);
        }
        if ui.add_enabled(count != (0, 0), Button::new("Save a copy of my known words")).clicked() {
            let file = store::export_dir().join(format!("Known words {}.json", store::date(store::now())));
            let known = self.engine.state().known.clone();
            self.import_note = match store::write_known(&file, &known) {
                Ok(()) => format!("Saved as {}.", file.display()),
                Err(problem) => format!("{problem:#}"),
            };
        }
        if !self.import_note.is_empty() {
            ui.label(RichText::new(&self.import_note).color(palette(ui).accent).size(13.0));
        }
    }

    fn import_known(&mut self, place: &std::path::Path) {
        self.import_note = match self.engine.import_known(place) {
            Ok((0, 0)) => "Everything in there was already known here.".into(),
            Ok((words, kanji)) => {
                self.import.clear();
                format!("Added {} and {}.", counted(words, "word", "words"), counted(kanji, "kanji", "kanji"))
            }
            Err(problem) => format!("Nothing was imported: {problem:#}"),
        };
    }

    /// Loads everything again after the data folder changed.
    fn reload(&mut self) {
        let fresh = State::load();
        let key = fresh.settings.toggle_key.clone();
        {
            let mut state = self.engine.state();
            state.session = fresh.session;
            state.known = fresh.known;
            state.settings = fresh.settings;
        }
        if let Err(problem) = self.toggle_key.set(key.as_deref()) {
            self.key_note = format!("{problem:#}");
        }
        self.folder = store::data_dir().display().to_string();
        self.notice = None;
    }
}

fn heading(ui: &Ui, rect: egui::Rect, text: &str) {
    let colours = palette(ui);
    let at = pos2(rect.left() + 6.0, rect.bottom() - 7.0);
    ui.painter().text(at, egui::Align2::LEFT_BOTTOM, text, FontId::proportional(14.0), colours.muted);
    ui.painter().hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, colours.line));
}

fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn note(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).color(palette(ui).muted).size(13.0));
}

/// Draws a link as a code for the phone's camera.
fn qr_code(ui: &mut Ui, link: &str) {
    let Ok(code) = qrcode::QrCode::new(link) else { return };
    // The white edge is part of the code.
    let (modules, edge) = (code.width(), 4);
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(190.0), Sense::hover());
    let size = rect.width() / (modules + 2 * edge) as f32;
    ui.painter().rect_filled(rect, 4.0, Color32::WHITE);
    for (i, colour) in code.to_colors().into_iter().enumerate() {
        if colour == qrcode::Color::Dark {
            let at = vec2((i % modules + edge) as f32, (i / modules + edge) as f32) * size;
            // Slightly larger, so that no light lines show in between.
            let module = egui::Rect::from_min_size(rect.min + at, Vec2::splat(size + 0.3));
            ui.painter().rect_filled(module, 0.0, Color32::BLACK);
        }
    }
}

fn languages(ui: &mut Ui, shown: &mut Languages) {
    ui.checkbox(&mut shown.english, "English");
    ui.checkbox(&mut shown.korean, "Korean (한국어)");
    ui.checkbox(&mut shown.vietnamese, "Vietnamese (Tiếng Việt)");
}

fn translations(ui: &mut Ui, s: &mut Settings) {
    ui.strong("Show in the Words and Kanji lists");
    languages(ui, &mut s.languages);
    ui.add_space(14.0);
    ui.strong("Put on Anki cards");
    let mut same = s.card_languages.is_none();
    if ui.checkbox(&mut same, "The same languages as in the lists").changed() {
        s.card_languages = (!same).then_some(s.languages);
    }
    if let Some(cards) = &mut s.card_languages {
        ui.indent("cards", |ui| languages(ui, cards));
    }
}

fn appearance(ui: &mut Ui, s: &mut Settings) {
    preview(ui, s);
    ui.add_space(10.0);
    ui.strong("Size");
    percentage(ui, &mut s.size, store::SIZE, "% of the text");
    ui.add_space(14.0);
    ui.strong("Text color");
    colour_choice(ui, &mut s.text_colour, "Same as the text in the window", [179, 64, 42]);
    ui.add_space(14.0);
    ui.strong("Background color");
    colour_choice(ui, &mut s.background, "Same as the page", [255, 246, 214]);
    note(ui, "Over videos and pictures, \"same as the page\" draws an outline instead of a background.");
    ui.add_space(14.0);
    ui.strong("Background opacity");
    percentage(ui, &mut s.opacity, 0.0..=1.0, "%");
    ui.add_space(14.0);
    let standard = Settings::default();
    let as_new = Settings {
        size: standard.size,
        text_colour: standard.text_colour,
        background: standard.background,
        opacity: standard.opacity,
        ..s.clone()
    };
    if ui.add_enabled(*s != as_new, Button::new("Back to the standard look")).clicked() {
        *s = as_new;
    }
}

fn percentage(ui: &mut Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>, unit: &str) {
    let mut percent = (*value * 100.0).round();
    let slider = Slider::new(&mut percent, range.start() * 100.0..=range.end() * 100.0).suffix(unit).fixed_decimals(0);
    if ui.add(slider).changed() {
        *value = percent / 100.0;
    }
}

fn colour_choice(ui: &mut Ui, value: &mut Option<Rgb>, automatic: &str, first: Rgb) {
    ui.horizontal(|ui| {
        if ui.radio(value.is_none(), automatic).clicked() {
            *value = None;
        }
        if ui.radio(value.is_some(), "My own").clicked() && value.is_none() {
            *value = Some(first);
        }
        if let Some(colour) = value {
            ui.color_edit_button_srgb(colour);
        }
    });
}

/// Shows furigana with these settings on a page and over a film.
fn preview(ui: &mut Ui, s: &Settings) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width().min(560.0), 96.0), Sense::hover());
    let (page, film) = rect.split_left_right_at_fraction(0.5);
    let (page, film) = (page.with_max_x(page.right() - 4.0), film.with_min_x(film.left() + 4.0));
    let words = [("漢字", "かんじ"), ("を", ""), ("読", "よ"), ("む", "")];
    let painter = ui.painter().with_clip_rect(page);
    painter.rect_filled(page, 6.0, Color32::WHITE);
    let style = Style { text: [34; 3], background: [255; 3], outline: None, plain: true };
    overlay::sample(&painter, page.center() + vec2(0.0, 14.0), 30.0, &words, style, s);
    let painter = ui.painter().with_clip_rect(film);
    for (i, colour) in [(62, 84, 98), (84, 110, 112), (120, 128, 104), (150, 120, 92)].into_iter().enumerate() {
        let width = film.width() / 4.0;
        let stripe = egui::Rect::from_min_size(film.min + vec2(width * i as f32, 0.0), vec2(width + 1.0, film.height()));
        painter.rect_filled(stripe, 0.0, Color32::from_rgb(colour.0, colour.1, colour.2));
    }
    let style = Style { text: [255; 3], background: [0; 3], outline: Some([0; 3]), plain: false };
    overlay::sample(&painter, film.center() + vec2(0.0, 14.0), 30.0, &words, style, s);
}

enum Action {
    Toggle,
    Remove,
}

/// One line of the log: the word, its meanings and the "known" switch.
fn row(
    ui: &mut Ui,
    known: bool,
    known_by_kanji: bool,
    hover: &str,
    removable: bool,
    word: impl FnOnce(&mut Ui, f32),
    lines: &[String],
) -> Option<Action> {
    let colours = palette(ui);
    let mut action = None;
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
    let word_width = (rect.width() * 0.3).clamp(110.0, 220.0);
    let action_width = BUTTON.x + BUTTON.y + 24.0;
    let part = |from: f32, to: f32| egui::Rect::from_min_max(pos2(from, rect.top()), pos2(to, rect.bottom()));

    let mut left = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(part(rect.left() + 6.0, rect.left() + word_width))
            .layout(Layout::left_to_right(Align::Center)),
    );
    word(&mut left, word_width - 16.0);

    let mut middle = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(part(rect.left() + word_width, rect.right() - action_width).shrink2(vec2(0.0, 5.0)))
            .layout(Layout::top_down(Align::Min)),
    );
    middle.spacing_mut().item_spacing.y = 0.0;
    let height: f32 = lines.len().min(3) as f32 * 17.0;
    middle.add_space(((ROW - 10.0 - height) / 2.0).max(0.0));
    for (i, line) in lines.iter().take(3).enumerate() {
        let text = RichText::new(line).size(13.0);
        let text = if i == 0 && !known { text } else { text.color(colours.muted) };
        middle.add(egui::Label::new(text).truncate());
    }

    let mut right = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(part(rect.right() - action_width, rect.right() - 4.0))
            .layout(Layout::right_to_left(Align::Center)),
    );
    if removable {
        // Drawn rather than written, so that it sits exactly in the middle.
        let button = right.add_sized(Vec2::splat(BUTTON.y), Button::new(""));
        let (middle, arm) = (button.rect.center(), 5.0);
        let stroke = Stroke::new(1.8, right.style().interact(&button).text_color());
        let stroke = Stroke { color: right.visuals().override_text_color.unwrap_or(stroke.color), ..stroke };
        for tilt in [1.0, -1.0] {
            right.painter().line_segment([middle - vec2(arm, arm * tilt), middle + vec2(arm, arm * tilt)], stroke);
        }
        if button.on_hover_text("Remove from the list, for example if it was misread").clicked() {
            action = Some(Action::Remove);
        }
    }
    let hint = if known { "Click to learn it again" } else { "Click when you know it: no more furigana for it" };
    let button = right
        .add_enabled(!known_by_kanji, Button::new("Known").selected(known).min_size(BUTTON))
        .on_hover_text(hint)
        .on_disabled_hover_text("Every kanji in this word is marked as known");
    if button.clicked() {
        action = Some(Action::Toggle);
    }

    ui.painter().hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, colours.line));
    if !hover.is_empty() {
        response.on_hover_text(hover);
    }
    action
}

/// Draws a word with its furigana, the way the overlay does.
pub fn ruby_word(ui: &mut Ui, lemma: &str, reading: &str, width: f32) {
    let colours = palette(ui);
    let chars: Vec<char> = lemma.chars().collect();
    let size = 25.0_f32.min(width / chars.len().max(1) as f32);
    let (rect, _) = ui.allocate_exact_size(vec2(size * chars.len() as f32, 50.0), Sense::hover());
    let text = ui.visuals().text_color();
    let painter = ui.painter();
    let base = rect.top() + 32.0;
    for (i, c) in chars.iter().enumerate() {
        let at = pos2(rect.left() + size * (i as f32 + 0.5), base);
        painter.text(at, egui::Align2::CENTER_CENTER, c, FontId::proportional(size), text);
    }
    for ruby in align(lemma, reading) {
        let span = size * ruby.range.len() as f32;
        let centre = rect.left() + size * (ruby.range.start as f32) + span / 2.0;
        let kana = 11.5_f32.min((span + size * 0.4) / ruby.kana.chars().count().max(1) as f32).max(7.0);
        let at = pos2(centre, base - size * 0.5 - 7.0);
        painter.text(at, egui::Align2::CENTER_CENTER, &ruby.kana, FontId::new(kana, fonts::furigana()), colours.accent);
    }
}

impl eframe::App for App {
    /// Also used for the overlay, where everything but the furigana must stay
    /// see-through. The main window paints its own background.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        overlay::show(ctx, &self.engine);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.dropped_files(ui);
        let colours = palette(ui);
        let panel = Frame::new().fill(colours.page).inner_margin(Margin::symmetric(14, 10));
        Panel::top("header").frame(panel).show_separator_line(false).show(ui, |ui| {
            self.header(ui);
            ui.add_space(4.0);
            self.tabs(ui);
        });
        Panel::bottom("footer").frame(panel).show(ui, |ui| self.footer(ui));
        CentralPanel::default().frame(panel.inner_margin(Margin { left: 14, right: 8, top: 0, bottom: 0 })).show(ui, |ui| {
            match self.tab {
                Tab::Live => {
                    let saved = self.live.show(ui, &self.engine, &mut self.lists);
                    self.report(saved);
                }
                Tab::Words => self.words(ui),
                Tab::Kanji => self.kanji(ui),
                Tab::Settings => self.settings(ui),
            }
        });
    }
}

pub const WINDOW: Vec2 = vec2(620.0, 640.0);

# Furigana Overlay

[![Build](../../actions/workflows/ci.yml/badge.svg)](../../actions/workflows/ci.yml)

Shows furigana over the kanji in any window you choose, in the same color as the text. It keeps a log of the words it reads, stops showing furigana for the ones you mark as known, and exports the rest to Anki with English, Korean and Vietnamese meanings.

It reads the screen image, so it works on browsers, games, visual novels and videos alike. Nothing is sent to the internet: text recognition and all dictionaries are built into the one program file.

## Use it

1. Open the page or game, then start Furigana Overlay.
2. Pick the window from the list at the top. Furigana appears within about half a second, and follows the text as it changes or scrolls.
3. **Live** shows the same text with furigana in the app itself. Click a word for its meaning, or to mark it as known. A picture can be read there too: drop a PNG or JPEG file on the window.
4. In **Words**, press **Known** to stop showing furigana for a word, and press it again to bring them back. In **Kanji**, do the same for a single kanji; a word loses its furigana once every kanji in it is known. The × removes a word that was misread.
5. **Export to Anki** writes an `.apkg` file to the `export` folder next to the program, with one card for each word you have not marked as known. **Open in Anki** imports it. Exporting again later does not create duplicate cards.

The latest words are at the top of the list, under **Most recent**. Settings has a slider for how many, from 5 to 20.

**Hide furigana** switches the overlay off and on. In Settings you can also choose a key for this that works in every program.

**Clear all** empties the Words and Kanji lists. What you marked as known is kept, and stays listed under **Known**.

**Settings > Translations** has a check box each for English, Korean and Vietnamese, for the lists. The Anki cards use the same languages unless you choose others there.

## On your phone

The phone app is a web page that the desktop app itself serves, for Android and iPhone browsers. It shows the text on screen with furigana, the Words and Kanji lists with Known, × and Clear all, the Anki export and most settings, all linked to the desktop app. Tap a word to see what it means.

1. In the desktop app, switch on **Settings > Phone > Let my phone connect to this app**. 
2. With the phone on the same network, point its camera at the code, or open the private link in its browser.
3. Enter the 4-character passkey shown there. The phone is then remembered until you disconnect it. **Add to Home Screen** in the phone's browser makes it open like an app.

If the link does not load:

- Enter all of it, beginning with `http://`, not `https://`. If the browser warns that the link is not secure, choose **Continue to site**. It says so about every page without encryption.
- Use the same Wi-Fi as the computer, not mobile data or a guest network, and switch off any VPN on both.
- On Windows, press **Allow in Windows Firewall** below the link. It lets in devices on your own network, for this app only. Do it again if you move the program to another folder.
- If the computer has several networks, try another one from the list beside **Copy link**.

**Read a photo** shows furigana on a photo or screenshot from the phone, such as a manga page. A web page can't draw over other apps on a phone.

For your security:

- The phone can't choose a window or see which windows are open. That stays in the desktop app.
- It is off until you switch it on, and only answers devices on private networks that have both the link and the passkey. After 5 wrong passkeys it stops accepting any for a minute, then for longer each time.
- **New passkey** disconnects every phone. You can also disconnect one at a time.
- A live picture of the chosen window is only shown on phones if you switch that on in the desktop app.
- The connection is not encrypted, so use it at home or on another network you trust, not on public Wi-Fi.

## How the furigana look

**Settings > Appearance** has the size, the text color, and the color and opacity of the background, with a preview. Unless you choose otherwise, furigana take the color of the text they belong to and the background of the page. Over videos and pictures they get an outline instead of a background.

Furigana go above the text, or to the right of a column. If other text is in the way there and the other side has more room, they go to that side instead. Where lines are packed tightly on both sides, they are made smaller.

## Videos and subtitles

Furigana for a subtitle stay in place until the subtitle is gone, in a window and in full screen.

In MPC-BE or MPC-HC, leave exclusive full screen switched off (in MPC-BE: Options > Video). Windows lets nothing draw over it. Normal full screen works. The app says so when a player is in exclusive mode.

With **Settings > Subtitles > Read a media player's subtitles ahead** switched on, the app reads the subtitle file of the video you are watching, so the furigana are ready before each subtitle appears. A small dot in the bottom right corner of the player goes from red to yellow to green meanwhile, and then disappears.

- It finds `srt`, `ass`, `ssa` and `vtt` files with the same name as the video, next to it or in a `Subs` folder, and Japanese text subtitles inside `mkv` and `webm` files.
- On Windows, the video is found in VLC (this needs VLC's list of recent media, which is on unless you switched it off) and in players that were started by opening the video file.
- The subtitles of streaming sites can't be read ahead by themselves. If you have the subtitle file, choose it in Settings or drop it on the app's window.
- Everything else, such as subtitles inside `mp4` files, picture subtitles and streams, is read from the screen as it appears.

## Where your data is

Your words, known kanji and settings are in the `data` folder next to the program, and decks go to `export`. You can choose another data folder in Settings; your data is copied there and the old folder is left alone. If the program is somewhere it can't write, such as Program Files, it uses your personal application folder instead. To update, replace the program file and keep both folders.

Data from version 0.1.0 is copied over on the first start.

To bring the words you know into another copy of the app, open **Settings > Data > Known words** in the new copy and choose `known.json` in the `data` folder of the old one, or drop that file on the window. They are added to the ones already there. **Save a copy of my known words** writes such a file to `export`, for another computer.

## On each system

- **Windows 10 or 11**: run `furigana-overlay.exe`. Set games to borderless or windowed mode, because nothing can be drawn over exclusive full screen. A few games don't let their picture be taken directly; the screen is copied for those, so keep them on top.
- **macOS**: build it on a Mac with `scripts/bundle-macos.sh`, then allow it under System Settings > Privacy & Security > Screen Recording and start it again.
- **Linux**: run `furigana-overlay`. It needs an X11 desktop with a compositor, which most desktops have. On Wayland it can only see apps that run through XWayland, which includes most games. Start Chrome or Edge with `--ozone-platform=x11`, or Firefox with `MOZ_ENABLE_WAYLAND=0`, to read web pages there. Install a font such as Noto Sans CJK to see kanji in the log. On Wayland, the key for hiding furigana works only while an XWayland program has focus.

## Vertical text and manga

Columns are read from right to left and furigana goes on their right side. Where the page already prints furigana, none is added. Hand-drawn lettering, sound effects and slanted text are often misread.

## Good to know

- Recognition is good but not perfect, above all with decorative or very small fonts. Enlarging the text helps.
- A reading is chosen from context and can be wrong for words with several readings, and for names.
- Many Korean and Vietnamese meanings were written by AI, because no complete free dictionary exists. Those are marked "(AI)" on the cards.

## Build it

Install [Rust](https://rustup.rs), then:

    cargo build --release

The program is `target/release/furigana-overlay`. Set `FURIGANA_BUILD` to give it a build number of your choice; without it, the time is used. The first build also needs a C compiler, for SQLite. `cargo test --release` runs the tests.

| File | What it does |
| --- | --- |
| `src/capture.rs` | Lists windows, follows one and takes pictures of it |
| `src/ocr.rs` | Finds and reads lines of text (PP-OCRv6 run by `rten`) |
| `src/text.rs` | Splits text into words and assigns readings to kanji |
| `src/colour.rs` | Works out text, background and outline colors |
| `src/engine.rs` | Background loop that rereads only what changed |
| `src/engine/video.rs` | Follows subtitles over a moving picture |
| `src/engine/ahead.rs` | Reads subtitles ahead in the background |
| `src/ink.rs` | Tells letters from the picture behind them |
| `src/subtitles.rs` | Finds and reads subtitle files |
| `src/overlay.rs` | The see-through window that draws the furigana |
| `src/app.rs` | The main window |
| `src/live.rs` | The Live tab |
| `src/lists.rs` | The word and kanji lists, for the main window and the phone |
| `src/phone.rs` | Serves the phone app: link, passkey, connected phones |
| `src/phone/http.rs` | The small web server under it |
| `src/phone/api.rs` | What a phone can ask the app for |
| `src/phone/page.html` | The phone app itself |
| `src/store.rs` | Data folder, word log and settings |
| `src/hotkey.rs` | The key that hides and shows furigana |
| `src/plain.rs` | Keeps Windows from drawing a border on the overlay |
| `src/firewall.rs` | Lets phones through Windows Firewall when asked to |
| `src/anki.rs` | Writes the Anki deck |
| `xtask/` | Rebuilds `assets/` from the sources in `scripts/fetch-sources.sh` |

Every push is tested and built on Windows, macOS and Linux by `.github/workflows/ci.yml`, and the programs are attached to the run. Pushing a tag such as `v0.0.5`, equal to the version in `Cargo.toml`, also publishes them as a release.

## Data and licenses

The code is under the MIT license, see `LICENSE`. The dictionaries, text recognition models and font keep their own licenses: see `CREDITS.txt` and the `licenses` folder, both in `assets/` in the source code. The dictionary data is CC BY-SA 4.0 and the example sentences are CC BY 2.0 FR, so keep those files with any copy you share. After changing the Rust libraries, refresh their list with `cargo about generate about.hbs -o assets/licenses/rust-libraries.html`.

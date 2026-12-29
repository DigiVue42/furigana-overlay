//! Lists windows, follows one of them and takes pictures of it.

use anyhow::Result;
use image::RgbImage;

#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    pub id: u64,
    pub title: String,
}

/// Where the window is on the desktop. Windows and Linux report physical
/// pixels; macOS reports points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placement {
    Closed,
    Minimised,
    Shown {
        bounds: Bounds,
        /// A window that has focus and may lie on top.
        cover: Option<Bounds>,
    },
}

pub use platform::Desktop;

#[cfg(any(windows, target_os = "macos"))]
mod platform {
    use anyhow::Context;
    use xcap::Window;

    use super::*;

    /// Pictures without content before the screen is copied instead.
    #[cfg(windows)]
    const BLANK: u32 = 20;

    pub struct Desktop {
        target: Option<Window>,
        /// The window that a player shows in full screen instead of `target`.
        #[cfg(windows)]
        stand_in: Option<Window>,
        #[cfg(windows)]
        searched: std::time::Instant,
        /// Blank pictures in a row.
        blank: u32,
    }

    /// Whether the inside of a window is one single colour. The frame does not
    /// count: Windows can draw that even where it can't draw the game inside.
    fn is_blank(image: &RgbImage) -> bool {
        let (w, h) = image.dimensions();
        let middle = *image.get_pixel(w / 2, h / 2);
        (h / 6..h - h / 12)
            .step_by(2)
            .all(|y| (w / 20..w - w / 20).step_by(2).all(|x| *image.get_pixel(x, y) == middle))
    }

    /// Copies the part of the screen the window is on. Needed for windows that
    /// Windows can't draw on request, such as some games.
    #[cfg(windows)]
    fn copy_screen(window: &Window) -> Result<RgbImage> {
        if !crate::plain::hide_from_capture() {
            anyhow::bail!("this window does not allow its picture to be taken");
        }
        let area = bounds(window).context("the window has closed")?;
        let monitor = window.current_monitor()?;
        let (mx, my) = (monitor.x()?, monitor.y()?);
        let (left, top) = (area.x.max(mx), area.y.max(my));
        let right = (area.x + area.w as i32).min(mx + monitor.width()? as i32);
        let bottom = (area.y + area.h as i32).min(my + monitor.height()? as i32);
        if right <= left || bottom <= top {
            anyhow::bail!("the window is off the screen");
        }
        let part = monitor.capture_region(
            (left - mx) as u32,
            (top - my) as u32,
            (right - left) as u32,
            (bottom - top) as u32,
        )?;
        let part = image::DynamicImage::ImageRgba8(part).into_rgb8();
        let mut whole = RgbImage::new(area.w, area.h);
        image::imageops::replace(&mut whole, &part, (left - area.x).into(), (top - area.y).into());
        Ok(whole)
    }

    fn bounds(window: &Window) -> Option<Bounds> {
        Some(Bounds {
            x: window.x().ok()?,
            y: window.y().ok()?,
            w: window.width().ok()?,
            h: window.height().ok()?,
        })
    }

    fn is_ours(window: &Window) -> bool {
        window.pid().is_ok_and(|pid| pid == std::process::id())
    }

    impl Desktop {
        pub fn connect() -> Result<Desktop> {
            Ok(Desktop {
                target: None,
                #[cfg(windows)]
                stand_in: None,
                #[cfg(windows)]
                searched: std::time::Instant::now(),
                blank: 0,
            })
        }

        pub fn windows(&mut self) -> Result<Vec<WindowInfo>> {
            Ok(Window::all()?
                .iter()
                .filter(|w| !is_ours(w) && bounds(w).is_some_and(|b| b.w > 120 && b.h > 80))
                .filter_map(|w| {
                    let app = w.app_name().unwrap_or_default();
                    let title = match w.title().unwrap_or_default() {
                        title if title.is_empty() => app,
                        title if app.is_empty() || title.contains(&app) => title,
                        title => format!("{title} ({app})"),
                    };
                    let id = w.id().ok()? as u64;
                    (!title.is_empty()).then_some(WindowInfo { id, title })
                })
                .collect())
        }

        pub fn select(&mut self, id: u64) -> Result<()> {
            self.blank = 0;
            #[cfg(windows)]
            {
                self.stand_in = None;
            }
            self.target = Window::all()?.into_iter().find(|w| w.id().is_ok_and(|i| i as u64 == id));
            Ok(())
        }

        /// The program that the chosen window belongs to.
        pub fn process(&self) -> Option<u32> {
            self.target.as_ref()?.pid().ok()
        }

        pub fn title(&self) -> Option<String> {
            self.target.as_ref()?.title().ok()
        }

        /// Notices when the player opens or closes a window for full screen, and
        /// keeps the overlay above whichever is shown.
        #[cfg(windows)]
        fn follow_full_screen(&mut self) {
            const PAUSE: std::time::Duration = std::time::Duration::from_millis(300);
            let Some(target) = &self.target else { return };
            let handle = |window: &Window| window.id().ok().map(|id| id as i32 as isize);
            if self.searched.elapsed() > PAUSE {
                self.searched = std::time::Instant::now();
                let found = target.pid().ok().zip(handle(target)).and_then(|(process, target)| {
                    crate::plain::full_screen_window(process, target)
                });
                if found != self.stand_in.as_ref().and_then(handle) {
                    self.blank = 0;
                    self.stand_in = found.and_then(|found| {
                        Window::all().ok()?.into_iter().find(|w| handle(w) == Some(found))
                    });
                }
            }
            if let Some(shown) = self.shown().and_then(handle) {
                crate::plain::keep_above(shown);
            }
        }

        /// The window to read.
        fn shown(&self) -> Option<&Window> {
            #[cfg(windows)]
            if self.stand_in.is_some() {
                return self.stand_in.as_ref();
            }
            self.target.as_ref()
        }

        /// Whether the chosen window has the screen to itself in a way that
        /// keeps every other window, and so the furigana, from showing.
        pub fn is_exclusive(&self) -> bool {
            #[cfg(windows)]
            return self.shown().is_some_and(|w| w.is_focused().unwrap_or(false)) && crate::plain::screen_is_taken();
            #[cfg(not(windows))]
            false
        }

        pub fn placement(&mut self) -> Placement {
            #[cfg(windows)]
            self.follow_full_screen();
            let Some(target) = self.shown() else { return Placement::Closed };
            if target.is_minimized().unwrap_or(false) {
                return Placement::Minimised;
            }
            // macOS stops listing windows that are minimised or on another Space.
            let Some(bounds_now) = bounds(target) else {
                return if cfg!(target_os = "macos") { Placement::Minimised } else { Placement::Closed };
            };
            let cover = if target.is_focused().unwrap_or(true) {
                None
            } else {
                Window::all().ok().and_then(|all| {
                    let front = all.iter().find(|w| w.is_focused().unwrap_or(false))?;
                    // The overlay itself lies exactly over the window.
                    bounds(front).filter(|b| *b != bounds_now)
                })
            };
            Placement::Shown { bounds: bounds_now, cover }
        }

        pub fn capture(&mut self) -> Result<RgbImage> {
            let blank = self.blank;
            let target = self.shown().context("no window is selected")?;
            // While the screen is copied, ask the window itself now and then:
            // it may only have been empty because it was still loading.
            #[cfg(windows)]
            if blank >= BLANK && blank % BLANK != 0 {
                let copy = copy_screen(target);
                self.blank = blank + 1;
                return copy;
            }
            let image = image::DynamicImage::ImageRgba8(target.capture_image()?).into_rgb8();
            // A player can become impossible to draw at any time, for example when
            // it goes to full screen.
            let now_blank = if is_blank(&image) { blank + 1 } else { 0 };
            #[cfg(windows)]
            if now_blank > BLANK {
                let copy = copy_screen(target);
                self.blank = now_blank;
                return copy;
            }
            self.blank = now_blank;
            Ok(image)
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use anyhow::{Context, bail};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt, ImageFormat, ImageOrder, MapState, Window};
    use x11rb::rust_connection::RustConnection;

    use super::*;

    x11rb::atom_manager! {
        Atoms: AtomsCookie {
            _NET_CLIENT_LIST_STACKING,
            _NET_CLIENT_LIST,
            _NET_ACTIVE_WINDOW,
            _NET_WM_NAME,
            _NET_WM_PID,
        }
    }

    pub struct Desktop {
        connection: RustConnection,
        root: Window,
        atoms: Atoms,
        target: Option<Window>,
    }

    impl Desktop {
        pub fn connect() -> Result<Desktop> {
            let (connection, screen) = RustConnection::connect(None)
                .context("could not reach an X11 display (on Wayland, XWayland must be enabled)")?;
            let root = connection.setup().roots[screen].root;
            let atoms = Atoms::new(&connection)?.reply()?;
            Ok(Desktop { connection, root, atoms, target: None })
        }

        fn numbers(&self, window: Window, property: Atom) -> Vec<u32> {
            self.connection
                .get_property(false, window, property, AtomEnum::ANY, 0, 4096)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .and_then(|reply| reply.value32().map(Iterator::collect))
                .unwrap_or_default()
        }

        fn title_of(&self, window: Window) -> String {
            [self.atoms._NET_WM_NAME, AtomEnum::WM_NAME.into()]
                .into_iter()
                .filter_map(|property| {
                    let cookie =
                        self.connection.get_property(false, window, property, AtomEnum::ANY, 0, 1024).ok()?;
                    Some(String::from_utf8_lossy(&cookie.reply().ok()?.value).trim().to_string())
                })
                .find(|title| !title.is_empty())
                .unwrap_or_default()
        }

        fn bounds(&self, window: Window) -> Option<Bounds> {
            let size = self.connection.get_geometry(window).ok()?.reply().ok()?;
            let at = self.connection.translate_coordinates(window, self.root, 0, 0).ok()?.reply().ok()?;
            Some(Bounds { x: at.dst_x.into(), y: at.dst_y.into(), w: size.width.into(), h: size.height.into() })
        }

        fn is_ours(&self, window: Window) -> bool {
            self.numbers(window, self.atoms._NET_WM_PID).first() == Some(&std::process::id())
        }

        pub fn windows(&mut self) -> Result<Vec<WindowInfo>> {
            let mut ids = self.numbers(self.root, self.atoms._NET_CLIENT_LIST_STACKING);
            if ids.is_empty() {
                ids = self.numbers(self.root, self.atoms._NET_CLIENT_LIST);
            }
            // The list runs from back to front.
            Ok(ids
                .into_iter()
                .rev()
                .filter(|&id| !self.is_ours(id) && self.bounds(id).is_some_and(|b| b.w > 120 && b.h > 80))
                .map(|id| WindowInfo { id: id.into(), title: self.title_of(id) })
                .filter(|w| !w.title.is_empty())
                .collect())
        }

        pub fn select(&mut self, id: u64) -> Result<()> {
            self.target = Some(id as Window);
            Ok(())
        }

        /// The program that the chosen window belongs to.
        pub fn process(&self) -> Option<u32> {
            self.numbers(self.target?, self.atoms._NET_WM_PID).first().copied()
        }

        pub fn title(&self) -> Option<String> {
            Some(self.title_of(self.target?))
        }

        pub fn placement(&mut self) -> Placement {
            let Some(target) = self.target else { return Placement::Closed };
            let state = self.connection.get_window_attributes(target).ok().and_then(|c| c.reply().ok());
            match state.map(|s| s.map_state) {
                None => return Placement::Closed,
                Some(MapState::VIEWABLE) => {}
                Some(_) => return Placement::Minimised,
            }
            let Some(bounds) = self.bounds(target) else { return Placement::Closed };
            let active = self.numbers(self.root, self.atoms._NET_ACTIVE_WINDOW).first().copied().unwrap_or(0);
            let cover = (active != 0 && active != target).then(|| self.bounds(active)).flatten();
            Placement::Shown { bounds, cover }
        }

        /// X11 has no such thing: the overlay always shows.
        pub fn is_exclusive(&self) -> bool {
            false
        }

        pub fn capture(&mut self) -> Result<RgbImage> {
            let target = self.target.context("no window is selected")?;
            let bounds = self.bounds(target).context("the window has closed")?;
            let screen = self.connection.get_geometry(self.root)?.reply()?;
            // X11 refuses to copy parts of a window that lie off the screen.
            let left = (-bounds.x).max(0);
            let top = (-bounds.y).max(0);
            let right = (bounds.w as i32).min(screen.width as i32 - bounds.x);
            let bottom = (bounds.h as i32).min(screen.height as i32 - bounds.y);
            if right <= left || bottom <= top {
                bail!("the window is off the screen");
            }
            let (w, h) = ((right - left) as u16, (bottom - top) as u16);
            let reply = self
                .connection
                .get_image(ImageFormat::Z_PIXMAP, target, left as i16, top as i16, w, h, !0)?
                .reply()?;
            let setup = self.connection.setup();
            let format = setup
                .pixmap_formats
                .iter()
                .find(|f| f.depth == reply.depth)
                .context("unknown pixel format")?;
            let visual = setup
                .roots
                .iter()
                .flat_map(|r| &r.allowed_depths)
                .flat_map(|d| &d.visuals)
                .find(|v| v.visual_id == reply.visual)
                .context("unknown colour format")?;
            let masks = [visual.red_mask, visual.green_mask, visual.blue_mask];
            let bytes = format.bits_per_pixel as usize / 8;
            if !(2..=4).contains(&bytes) || masks.contains(&0) {
                bail!("this display uses an unsupported colour format");
            }
            let pad = format.scanline_pad as usize / 8;
            let stride = (w as usize * bytes).div_ceil(pad) * pad;
            let little = setup.image_byte_order == ImageOrder::LSB_FIRST;
            let mut image = RgbImage::new(bounds.w, bounds.h);
            if bytes == 4 && little && masks == [0xff_0000, 0xff00, 0xff] {
                // Nearly every screen; much faster than the general case below.
                let line = bounds.w as usize * 3;
                for (y, row) in reply.data.chunks_exact(stride).take(h as usize).enumerate() {
                    let start = (y + top as usize) * line + left as usize * 3;
                    let target = &mut image.as_mut()[start..start + w as usize * 3];
                    for (to, from) in target.as_chunks_mut::<3>().0.iter_mut().zip(row.as_chunks::<4>().0) {
                        *to = [from[2], from[1], from[0]];
                    }
                }
                return Ok(image);
            }
            for (y, row) in reply.data.chunks_exact(stride).take(h as usize).enumerate() {
                for (x, pixel) in row.chunks_exact(bytes).take(w as usize).enumerate() {
                    let value = pixel.iter().enumerate().fold(0u32, |value, (i, &b)| {
                        value | u32::from(b) << (8 * if little { i } else { bytes - 1 - i })
                    });
                    let channel = |mask: u32| {
                        let shift = mask.trailing_zeros();
                        (u64::from((value & mask) >> shift) * 255 / u64::from(mask >> shift)) as u8
                    };
                    image.put_pixel(x as u32 + left as u32, y as u32 + top as u32, image::Rgb(masks.map(channel)));
                }
            }
            Ok(image)
        }
    }
}

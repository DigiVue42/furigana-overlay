//! The optional key that switches the overlay on and off from any program.

use anyhow::{Context, Result, anyhow, bail};
use eframe::egui::{Event, InputState, Key, Modifiers};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

pub struct ToggleKey {
    /// Missing where the system offers no such keys, such as pure Wayland.
    manager: Option<GlobalHotKeyManager>,
    current: Option<HotKey>,
}

impl ToggleKey {
    /// Must be called on the main thread. `pressed` runs on each press.
    pub fn new(pressed: impl Fn() + Send + Sync + 'static) -> ToggleKey {
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state == HotKeyState::Pressed {
                pressed();
            }
        }));
        ToggleKey { manager: GlobalHotKeyManager::new().ok(), current: None }
    }

    /// Uses `key` from now on, or none.
    pub fn set(&mut self, key: Option<&str>) -> Result<()> {
        let wanted = key.map(str::parse::<HotKey>).transpose().context("that key can't be used")?;
        if wanted == self.current {
            return Ok(());
        }
        let Some(manager) = &self.manager else {
            if wanted.is_none() {
                return Ok(());
            }
            bail!("this system does not support keys that work in every program");
        };
        // The old key goes only once the new one works.
        if let Some(wanted) = wanted {
            manager.register(wanted).map_err(|_| {
                anyhow!("{} can't be used. Another program may already use it.", label(key.unwrap_or_default()))
            })?;
        }
        if let Some(old) = std::mem::replace(&mut self.current, wanted) {
            manager.unregister(old)?;
        }
        Ok(())
    }
}

/// The key combination being pressed right now, if it is suitable.
pub enum Pressed {
    Nothing,
    Cancelled,
    /// A plain letter would stop working in every other program.
    NeedsModifier,
    Combination(String),
}

pub fn pressed(input: &InputState) -> Pressed {
    let press = input.events.iter().find_map(|event| match event {
        Event::Key { key, pressed: true, repeat: false, modifiers, .. } if !is_modifier(*key) => {
            Some((*key, *modifiers))
        }
        _ => None,
    });
    let Some((key, modifiers)) = press else { return Pressed::Nothing };
    if key == Key::Escape {
        return Pressed::Cancelled;
    }
    combination(key, modifiers).map_or(Pressed::NeedsModifier, Pressed::Combination)
}

/// Ctrl and the like are reported as keys too; they only count with another.
fn is_modifier(key: Key) -> bool {
    ["Shift", "Control", "Alt", "Super", "Meta", "Command"].iter().any(|name| key.name().starts_with(name))
}

fn combination(key: Key, modifiers: Modifiers) -> Option<String> {
    let function = key >= Key::F1 && key <= Key::F24;
    if !function && !(modifiers.ctrl || modifiers.alt || modifiers.mac_cmd) {
        return None;
    }
    let held = [
        (modifiers.ctrl, "control+"),
        (modifiers.alt, "alt+"),
        (modifiers.shift, "shift+"),
        (modifiers.mac_cmd, "meta+"),
    ];
    let text: String = held.iter().filter(|(on, _)| *on).map(|(_, name)| *name).chain([key.name()]).collect();
    // Some keys have no name in common between the two libraries.
    text.parse::<HotKey>().is_ok().then_some(text)
}

/// "control+shift+F" as people write it: "Ctrl + Shift + F".
pub fn label(key: &str) -> String {
    let part = |p: &str| match p {
        "control" => "Ctrl".to_string(),
        "alt" if cfg!(target_os = "macos") => "Option".into(),
        "alt" => "Alt".into(),
        "shift" => "Shift".into(),
        "meta" => "Command".into(),
        other => other.into(),
    };
    key.split('+').map(part).collect::<Vec<_>>().join(" + ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_keys_that_do_not_block_typing() {
        assert_eq!(combination(Key::F, Modifiers::NONE), None);
        assert_eq!(combination(Key::F, Modifiers::SHIFT), None);
        assert_eq!(combination(Key::F8, Modifiers::NONE).as_deref(), Some("F8"));
        assert!(is_modifier(Key::ShiftLeft) && is_modifier(Key::ControlRight) && !is_modifier(Key::S));
        let both = Modifiers::CTRL | Modifiers::SHIFT;
        let key = combination(Key::F, both).unwrap();
        assert_eq!(label(&key), "Ctrl + Shift + F");
        for key in [Key::Num1, Key::Space, Key::Comma, Key::Home, Key::ArrowUp] {
            assert!(combination(key, Modifiers::ALT).is_some(), "{key:?}");
        }
    }
}

//! Keybinding resolution: default chords overridable via `[keys]` in config.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use allwatch_core::config::schema::KeyConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
    FocusNext,
    FocusPrev,
    Up,
    Down,
    Top,
    Bottom,
    MarkA,
    MarkB,
    MarkFolderA,
    MarkFolderB,
    CompareFolders,
    DiffMarked,
    DiffVsCurrent,
    Restore,
    ToggleTrack,
    ToggleScope,
    CreateLabel,
    Refresh,
    Help,
    Search,
    ScrollDiffUp,
    ScrollDiffDown,
    ToggleCompact,
    IncContext,
    DecContext,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Chord {
    code: KeyCode,
    mods: KeyModifiers,
}

fn normalize(mut chord: Chord) -> Chord {
    // A character already encodes its case; drop SHIFT to match reliably.
    if matches!(chord.code, KeyCode::Char(_)) {
        chord.mods.remove(KeyModifiers::SHIFT);
    }
    chord
}

fn parse_chord(s: &str) -> Option<Chord> {
    let mut mods = KeyModifiers::empty();
    let parts: Vec<&str> = s.split('+').collect();
    let (key, modifiers) = parts.split_last()?;
    for m in modifiers {
        match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= KeyModifiers::CONTROL,
            "alt" | "meta" => mods |= KeyModifiers::ALT,
            "shift" => mods |= KeyModifiers::SHIFT,
            _ => return None,
        }
    }
    let code = match *key {
        "Tab" | "tab" => KeyCode::Tab,
        "BackTab" | "backtab" => KeyCode::BackTab,
        "Enter" | "enter" | "Return" | "return" => KeyCode::Enter,
        "Esc" | "esc" | "Escape" | "escape" => KeyCode::Esc,
        "Space" | "space" => KeyCode::Char(' '),
        "Up" | "up" => KeyCode::Up,
        "Down" | "down" => KeyCode::Down,
        "Left" | "left" => KeyCode::Left,
        "Right" | "right" => KeyCode::Right,
        "PageUp" | "pageup" => KeyCode::PageUp,
        "PageDown" | "pagedown" => KeyCode::PageDown,
        "Home" | "home" => KeyCode::Home,
        "End" | "end" => KeyCode::End,
        "Backspace" | "backspace" => KeyCode::Backspace,
        "Delete" | "delete" => KeyCode::Delete,
        other => {
            let mut chars = other.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None; // unknown multi-char key name
            }
            KeyCode::Char(c)
        }
    };
    Some(normalize(Chord { code, mods }))
}

fn action_from_name(name: &str) -> Option<Action> {
    Some(match name {
        "quit" => Action::Quit,
        "focus_next" => Action::FocusNext,
        "focus_prev" => Action::FocusPrev,
        "up" => Action::Up,
        "down" => Action::Down,
        "top" => Action::Top,
        "bottom" => Action::Bottom,
        "mark_a" => Action::MarkA,
        "mark_b" => Action::MarkB,
        "mark_folder_a" => Action::MarkFolderA,
        "mark_folder_b" => Action::MarkFolderB,
        "compare_folders" => Action::CompareFolders,
        "diff_marked" => Action::DiffMarked,
        "diff_vs_current" => Action::DiffVsCurrent,
        "restore" => Action::Restore,
        "toggle_track" => Action::ToggleTrack,
        "toggle_scope" => Action::ToggleScope,
        "create_label" => Action::CreateLabel,
        "refresh" => Action::Refresh,
        "help" => Action::Help,
        "search" => Action::Search,
        "scroll_diff_up" => Action::ScrollDiffUp,
        "scroll_diff_down" => Action::ScrollDiffDown,
        "toggle_compact" => Action::ToggleCompact,
        "inc_context" => Action::IncContext,
        "dec_context" => Action::DecContext,
        "cancel" => Action::Cancel,
        _ => return None,
    })
}

pub struct Keymap {
    bindings: Vec<(Chord, Action)>,
}

impl Default for Keymap {
    fn default() -> Self {
        let defaults: &[(&str, Action)] = &[
            ("q", Action::Quit),
            ("Tab", Action::FocusNext),
            ("BackTab", Action::FocusPrev),
            ("k", Action::Up),
            ("Up", Action::Up),
            ("j", Action::Down),
            ("Down", Action::Down),
            ("g", Action::Top),
            ("G", Action::Bottom),
            ("a", Action::MarkA),
            ("b", Action::MarkB),
            ("A", Action::MarkFolderA),
            ("B", Action::MarkFolderB),
            ("f", Action::CompareFolders),
            ("d", Action::DiffMarked),
            ("D", Action::DiffVsCurrent),
            ("r", Action::Restore),
            ("t", Action::ToggleTrack),
            ("p", Action::ToggleScope),
            ("L", Action::CreateLabel),
            ("R", Action::Refresh),
            ("?", Action::Help),
            ("/", Action::Search),
            ("ctrl+u", Action::ScrollDiffUp),
            ("PageUp", Action::ScrollDiffUp),
            ("ctrl+d", Action::ScrollDiffDown),
            ("PageDown", Action::ScrollDiffDown),
            ("c", Action::ToggleCompact),
            ("+", Action::IncContext),
            ("=", Action::IncContext),
            ("-", Action::DecContext),
            ("Esc", Action::Cancel),
        ];
        let bindings = defaults
            .iter()
            .filter_map(|(s, a)| parse_chord(s).map(|c| (c, *a)))
            .collect();
        Keymap { bindings }
    }
}

impl Keymap {
    /// Build the default keymap with `[keys]` overrides applied.
    pub fn from_config(keys: &KeyConfig) -> Self {
        let mut km = Keymap::default();
        for (name, binding) in &keys.0 {
            let Some(action) = action_from_name(name) else {
                continue;
            };
            // Replace the default chords for this action.
            km.bindings.retain(|(_, a)| *a != action);
            for key in binding.keys() {
                if let Some(chord) = parse_chord(key) {
                    km.bindings.push((chord, action));
                }
            }
        }
        km
    }

    pub fn resolve(&self, ev: KeyEvent) -> Option<Action> {
        let chord = normalize(Chord {
            code: ev.code,
            mods: ev.modifiers,
        });
        self.bindings
            .iter()
            .find(|(c, _)| *c == chord)
            .map(|(_, a)| *a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_defaults() {
        let km = Keymap::default();
        let ev = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::empty());
        assert_eq!(km.resolve(ev), Some(Action::Quit));
        let ev = KeyEvent::new(KeyCode::Char('D'), KeyModifiers::SHIFT);
        assert_eq!(km.resolve(ev), Some(Action::DiffVsCurrent));
        let ev = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(km.resolve(ev), Some(Action::ScrollDiffUp));
    }

    #[test]
    fn override_replaces_default() {
        use allwatch_core::config::schema::{KeyBinding, KeyConfig};
        let mut map = std::collections::BTreeMap::new();
        map.insert("quit".to_string(), KeyBinding::One("x".to_string()));
        let km = Keymap::from_config(&KeyConfig(map));
        assert_eq!(
            km.resolve(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty())),
            Some(Action::Quit)
        );
        // The default 'q' no longer quits.
        assert_eq!(
            km.resolve(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::empty())),
            None
        );
    }
}

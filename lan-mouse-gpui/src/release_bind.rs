//! The keys that give the input back to this device: how they are shown, and
//! how a new combination is recorded.

use input_event::scancode::Linux::{self, *};
use lan_mouse_ipc::MIN_RELEASE_BIND_KEYS;

/// Which side of the keyboard a modifier is on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    Left,
    Right,
}

/// One key as shown in a key cap.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyCap {
    /// `None` for keys that exist once
    pub side: Option<Side>,
    pub symbol: String,
}

/// ctrl, shift, alt, meta: the order in which macOS lists them
fn modifier(key: u32) -> Option<(usize, Side)> {
    use Side::*;
    Some(match Linux::try_from(key).ok()? {
        KeyLeftCtrl => (0, Left),
        KeyRightCtrl => (0, Right),
        KeyLeftShift => (1, Left),
        KeyRightShift => (1, Right),
        KeyLeftAlt => (2, Left),
        KeyRightAlt => (2, Right),
        KeyLeftMeta => (3, Left),
        KeyRightMeta => (3, Right),
        _ => return None,
    })
}

const MODIFIERS: [&str; 4] = if cfg!(target_os = "macos") {
    ["⌃", "⇧", "⌥", "⌘"]
} else if cfg!(windows) {
    ["Ctrl", "Shift", "Alt", "Win"]
} else {
    ["Ctrl", "Shift", "Alt", "Super"]
};

fn symbol(key: u32) -> String {
    let Ok(key) = Linux::try_from(key) else {
        return format!("#{key}");
    };
    let symbol = match key {
        KeyMinus => "-",
        KeyEqual => "=",
        KeyLeftBrace => "[",
        KeyRightBrace => "]",
        KeySemicolon => ";",
        KeyApostrophe => "'",
        KeyGrave => "`",
        KeyBackslash => "\\",
        KeyComma => ",",
        KeyDot => ".",
        KeySlash => "/",
        KeyUp => "↑",
        KeyDown => "↓",
        KeyLeft => "←",
        KeyRight => "→",
        // the names of the others are readable without their prefix
        _ => return format!("{key:?}").trim_start_matches("Key").to_owned(),
    };
    symbol.to_owned()
}

/// The keys of a bind in the order they are shown.
pub fn key_caps(bind: &[u32]) -> Vec<KeyCap> {
    let mut keys = bind.to_vec();
    keys.sort_by_key(|&key| modifier(key).map_or((MODIFIERS.len(), 0), |(i, s)| (i, s as usize)));
    keys.into_iter()
        .map(|key| match modifier(key) {
            Some((i, side)) => KeyCap {
                side: Some(side),
                symbol: MODIFIERS[i].to_owned(),
            },
            None => KeyCap {
                side: None,
                symbol: symbol(key),
            },
        })
        .collect()
}

/// The side all keys are on, if they are on the same one.
pub fn common_side(caps: &[KeyCap]) -> Option<Side> {
    let side = caps.first()?.side?;
    caps.iter()
        .all(|cap| cap.side == Some(side))
        .then_some(side)
}

/// What to do with a key event while a combination is recorded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Recorded {
    /// it is part of the combination
    Taken,
    /// it keeps its usual meaning, such as closing the dialog
    Ignored,
}

/// Records the most keys that were held at the same time. The combination
/// stays when the keys are released; the next key press starts a new one.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Recorder {
    held: Vec<u32>,
    combination: Vec<u32>,
}

impl Recorder {
    /// starts with a combination to show until a key is pressed
    pub fn new(combination: Vec<u32>) -> Self {
        Self {
            held: vec![],
            combination,
        }
    }

    pub fn press(&mut self, key: u32) -> Recorded {
        let Ok(code) = Linux::try_from(key) else {
            return Recorded::Ignored;
        };
        // Lock keys report their state instead of being held, and the others
        // have to work in the dialog when they are pressed on their own.
        let operates_dialog = matches!(code, KeyEsc | KeyTab | KeyEnter | KeyKpEnter | KeySpace);
        if matches!(code, KeyCapsLock | KeyNumLock | KeyScrollLock)
            || self.held.is_empty() && operates_dialog
        {
            return Recorded::Ignored;
        }
        if !self.held.contains(&key) {
            if self.held.is_empty() {
                self.combination.clear();
            }
            self.held.push(key);
            if self.held.len() > self.combination.len() {
                self.combination.clone_from(&self.held);
            }
        }
        Recorded::Taken
    }

    pub fn release(&mut self, key: u32) -> Recorded {
        match self.held.iter().position(|&held| held == key) {
            Some(i) => {
                self.held.remove(i);
                Recorded::Taken
            }
            None => Recorded::Ignored,
        }
    }

    /// Forgets which keys are held, e.g. because another window has the
    /// keyboard and their release will not be seen.
    pub fn release_all(&mut self) {
        self.held.clear();
    }

    pub fn combination(&self) -> &[u32] {
        &self.combination
    }

    pub fn can_save(&self) -> bool {
        self.held.is_empty() && self.combination.len() >= MIN_RELEASE_BIND_KEYS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lan_mouse_ipc::DEFAULT_RELEASE_BIND;

    fn symbols(bind: &[u32]) -> Vec<String> {
        key_caps(bind).into_iter().map(|cap| cap.symbol).collect()
    }

    #[test]
    fn default_bind_is_on_the_left() {
        assert_eq!(symbols(&DEFAULT_RELEASE_BIND), MODIFIERS);
        assert_eq!(
            common_side(&key_caps(&DEFAULT_RELEASE_BIND)),
            Some(Side::Left)
        );
    }

    #[test]
    fn mixed_binds_have_no_common_side() {
        let caps = key_caps(&[KeyA as u32, KeyRightCtrl as u32, KeyLeftCtrl as u32]);
        assert_eq!(caps[0].side, Some(Side::Left));
        assert_eq!(caps[1].side, Some(Side::Right));
        assert_eq!((caps[2].side, caps[2].symbol.as_str()), (None, "A"));
        assert_eq!(common_side(&caps), None);
        assert_eq!(common_side(&[]), None);
        assert_eq!(symbols(&[KeyF1 as u32, 100_000]), ["F1", "#100000"]);
    }

    #[test]
    fn keeps_the_largest_combination_after_release() {
        let (ctrl, alt, a) = (KeyLeftCtrl as u32, KeyLeftAlt as u32, KeyA as u32);
        let mut recorder = Recorder::new(DEFAULT_RELEASE_BIND.to_vec());
        assert!(recorder.can_save());
        recorder.press(ctrl);
        assert_eq!(recorder.combination(), [ctrl]);
        recorder.press(alt);
        recorder.press(alt);
        assert!(!recorder.can_save(), "still held");
        recorder.release(ctrl);
        recorder.release(alt);
        assert_eq!(recorder.combination(), [ctrl, alt]);
        assert!(recorder.can_save());
        // a new attempt replaces it
        recorder.press(a);
        recorder.release(a);
        assert_eq!(recorder.combination(), [a]);
        assert!(!recorder.can_save(), "a single key is not enough");
    }

    #[test]
    fn dialog_keys_work_unless_combined() {
        let mut recorder = Recorder::default();
        for key in [KeyEsc, KeyTab, KeyEnter, KeySpace, KeyCapsLock] {
            assert_eq!(recorder.press(key as u32), Recorded::Ignored);
        }
        assert_eq!(recorder.press(KeyLeftCtrl as u32), Recorded::Taken);
        assert_eq!(recorder.press(KeyEsc as u32), Recorded::Taken);
        assert_eq!(recorder.press(KeyCapsLock as u32), Recorded::Ignored);
        assert_eq!(recorder.release(KeyA as u32), Recorded::Ignored);
        recorder.release_all();
        assert!(recorder.can_save());
    }
}

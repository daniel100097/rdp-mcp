//! Key names (xdotool style, as models know them) to X11 keysyms for VNC and scancodes for RDP.

use clap::ValueEnum;
use serde::Deserialize;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Key {
    /// Text, independent of any keyboard layout.
    Char(char),
    /// A physical key. Scancodes with an 0xE0 prefix are extended keys.
    Physical { keysym: u32, scancode: u16 },
}

impl Key {
    pub fn keysym(self) -> u32 {
        match self {
            Key::Physical { keysym, .. } => keysym,
            // Latin-1 keysyms equal the code point, everything else is offset.
            Key::Char(c) if (c as u32) < 0x100 => c as u32,
            Key::Char(c) => 0x0100_0000 + c as u32,
        }
    }

    pub fn is_modifier(self) -> bool {
        matches!(self, Key::Physical { keysym: 0xFFE1..=0xFFEE | 0xFE03, .. })
    }
}

/// The keyboard layout of an RDP desktop, for pressing the keys that a person would press.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Keyboard {
    #[default]
    Us,
    De,
}

/// The scancode of the first key and what the keys from there on type: alone, with shift and with AltGr.
type Row = (u16, [&'static str; 3]);

const US: &[Row] = &[
    (0x02, ["1234567890-=", "!@#$%^&*()_+", ""]),
    (0x10, ["qwertyuiop[]", "QWERTYUIOP{}", ""]),
    (0x1E, ["asdfghjkl;'`", "ASDFGHJKL:\"~", ""]),
    (0x2B, ["\\zxcvbnm,./", "|ZXCVBNM<>?", ""]),
];
/// Without the acute accent, because typing it alone differs between Linux and Windows.
const DE: &[Row] = &[
    (0x02, ["1234567890ß", "!\"§$%&/()=?`", " ²³   {[]}\\"]),
    (0x10, ["qwertzuiopü+", "QWERTZUIOPÜ*", "@ €        ~"]),
    (0x1E, ["asdfghjklöä^", "ASDFGHJKLÖÄ°", ""]),
    (0x2B, ["#yxcvbnm,.-", "'YXCVBNM;:_", "       µ"]),
    (0x56, ["<", ">", "|"]),
];

impl Keyboard {
    /// The number that RDP knows the layout by.
    pub fn id(self) -> u32 {
        match self {
            Keyboard::Us => 0x409,
            Keyboard::De => 0x407,
        }
    }

    /// The keys to hold for `c`, in order.
    fn chord(self, c: char) -> Option<Vec<Key>> {
        if c == ' ' {
            return Some(vec![named("space")?]); // a gap in the rows
        }
        let rows = match self {
            Keyboard::Us => US,
            Keyboard::De => DE,
        };
        rows.iter().find_map(|(first, levels)| {
            levels.iter().zip([None, Some("shift"), Some("altgr")]).find_map(|(level, modifier)| {
                let scancode = first + level.chars().position(|key| key == c)? as u16;
                let key = Key::Physical { keysym: Key::Char(c).keysym(), scancode };
                Some(modifier.and_then(named).into_iter().chain([key]).collect())
            })
        })
    }

    /// Whether the key for `c` waits for the next one, to put an accent on it.
    fn is_dead(self, c: char) -> bool {
        self == Keyboard::De && matches!(c, '^' | '`')
    }
}

/// What to press for `text`, one list of keys to hold after the other. An empty one is a pause. Without a keyboard, the
/// server gets the characters and has to find the keys. That does not depend on the layout, but KDE mixes up shift.
pub fn typing(text: &str, keyboard: Option<Keyboard>) -> Result<Vec<Vec<Key>>, String> {
    let mut chords = vec![];
    for c in text.chars().filter(|&c| c != '\r') {
        let is_dead = keyboard.is_some_and(|keyboard| keyboard.is_dead(c));
        if is_dead {
            chords.push(vec![]); // KDE inserts the accent before letters that the program is still busy with
        }
        chords.push(match (c, keyboard) {
            ('\n', _) => vec![named("return").unwrap()],
            ('\t', _) => vec![named("tab").unwrap()],
            (c, None) => vec![Key::Char(c)],
            (c, Some(keyboard)) => keyboard
                .chord(c)
                .ok_or_else(|| format!("nothing was typed, because the {keyboard:?} keyboard has no {c:?}"))?,
        });
        if is_dead {
            chords.push(vec![named("space").unwrap()]);
        }
    }
    Ok(chords)
}

/// Parses `ctrl+shift+t` into the keys to hold, in order.
pub fn parse_combo(combo: &str, keyboard: Keyboard) -> Result<Vec<Key>, String> {
    let mut keys = vec![];
    for name in combo.split('+') {
        let lower = name.trim().to_lowercase();
        let mut chars = lower.chars();
        let pressed = match (named(&lower), lower.as_str(), chars.next(), chars.next()) {
            (Some(key), ..) => Some(vec![key]),
            (_, "minus", ..) => keyboard.chord('-'),
            (_, _, Some(c), None) => keyboard.chord(c),
            _ => None,
        };
        keys.extend(pressed.ok_or_else(|| {
            format!("unknown key {name:?} in {combo:?}, use names like ctrl, shift, alt, super, Return, Escape, Tab, F5, Page_Down, plus, a")
        })?);
    }
    Ok(keys)
}

fn named(name: &str) -> Option<Key> {
    let (keysym, scancode) = match name {
        "ctrl" | "control" | "control_l" => (0xFFE3, 0x1D),
        "shift" | "shift_l" => (0xFFE1, 0x2A),
        "alt" | "alt_l" | "option" => (0xFFE9, 0x38),
        "altgr" | "alt_r" | "iso_level3_shift" => (0xFE03, 0xE038),
        "super" | "super_l" | "win" | "windows" | "meta" | "cmd" => (0xFFEB, 0xE05B),
        "return" | "enter" => (0xFF0D, 0x1C),
        "escape" | "esc" => (0xFF1B, 0x01),
        "tab" => (0xFF09, 0x0F),
        "backspace" => (0xFF08, 0x0E),
        "space" => (0x20, 0x39),
        "delete" | "del" => (0xFFFF, 0xE053),
        "insert" => (0xFF63, 0xE052),
        "home" => (0xFF50, 0xE047),
        "end" => (0xFF57, 0xE04F),
        "page_up" | "pageup" | "prior" => (0xFF55, 0xE049),
        "page_down" | "pagedown" | "next" => (0xFF56, 0xE051),
        "left" => (0xFF51, 0xE04B),
        "up" => (0xFF52, 0xE048),
        "right" => (0xFF53, 0xE04D),
        "down" => (0xFF54, 0xE050),
        "caps_lock" | "capslock" => (0xFFE5, 0x3A),
        "print" | "printscreen" => (0xFF61, 0xE037),
        "menu" => (0xFF67, 0xE05D),
        "plus" => ('+' as u32, 0x4E), // keypad, so it needs no shift
        _ => return function_key(name),
    };
    Some(Key::Physical { keysym, scancode })
}

fn function_key(name: &str) -> Option<Key> {
    let n: u16 = name.strip_prefix('f')?.parse().ok()?;
    let scancode = match n {
        1..=10 => 0x3B + n - 1,
        11 | 12 => 0x57 + n - 11,
        _ => return None,
    };
    Some(Key::Physical { keysym: 0xFFBE + n as u32 - 1, scancode })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIFT: Key = Key::Physical { keysym: 0xFFE1, scancode: 0x2A };
    const ALTGR: Key = Key::Physical { keysym: 0xFE03, scancode: 0xE038 };
    const SPACE: Key = Key::Physical { keysym: 0x20, scancode: 0x39 };

    fn key(keysym: u32, scancode: u16) -> Key {
        Key::Physical { keysym, scancode }
    }

    #[test]
    fn combos() {
        let us = |combo| parse_combo(combo, Keyboard::Us);
        assert_eq!(us("ctrl+c"), Ok(vec![key(0xFFE3, 0x1D), key('c' as u32, 0x2E)]));
        assert_eq!(us("Alt+F4"), Ok(vec![key(0xFFE9, 0x38), key(0xFFC1, 0x3E)]));
        assert_eq!(us("F12"), Ok(vec![key(0xFFC9, 0x58)]));
        assert_eq!(us("/"), Ok(vec![key('/' as u32, 0x35)]));
        assert_eq!(us("minus"), Ok(vec![key('-' as u32, 0x0C)]));
        assert!(us("ctrl+").is_err());
        assert!(us("nope").is_err());
        let modifiers =
            us("ctrl+shift+alt+altgr+super+a+F1+Return").unwrap().iter().filter(|key| key.is_modifier()).count();
        assert_eq!(modifiers, 5);
        let de = |combo| parse_combo(combo, Keyboard::De);
        assert_eq!(de("ctrl+z"), Ok(vec![key(0xFFE3, 0x1D), key('z' as u32, 0x15)]));
        assert_eq!(de("minus"), Ok(vec![key('-' as u32, 0x35)]));
        assert_eq!(de("/"), Ok(vec![SHIFT, key('/' as u32, 0x08)]));
    }

    #[test]
    fn text() {
        assert_eq!(
            typing("/ä\r\n", None),
            Ok(vec![vec![Key::Char('/')], vec![Key::Char('ä')], vec![key(0xFF0D, 0x1C)]])
        );
        assert_eq!(Key::Char('ä').keysym(), 0xE4);
        assert_eq!(Key::Char('€').keysym(), 0x0100_20AC);

        let de = |text| typing(text, Some(Keyboard::De));
        assert_eq!(de("7/"), Ok(vec![vec![key('7' as u32, 0x08)], vec![SHIFT, key('/' as u32, 0x08)]]));
        assert_eq!(
            de("\\ ^"),
            Ok(vec![
                vec![ALTGR, key('\\' as u32, 0x0C)],
                vec![SPACE],
                vec![],
                vec![key('^' as u32, 0x29)],
                vec![SPACE]
            ])
        );
        assert!(de("aé").is_err());

        // Only the accents need more, a pause before and space after them.
        let ascii: String = (' '..='~').collect();
        assert_eq!(typing(&ascii, Some(Keyboard::Us)).unwrap().len(), 95);
        assert_eq!(de(&ascii).unwrap().len(), 95 + 4);
    }
}

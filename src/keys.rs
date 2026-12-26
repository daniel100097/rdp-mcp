//! Key names (xdotool style, as models know them) to X11 keysyms for VNC and scancodes for RDP.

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

    /// The key that types `c`.
    pub fn typing(c: char) -> Key {
        match c {
            '\n' => named("return").unwrap(),
            '\t' => named("tab").unwrap(),
            c => Key::Char(c),
        }
    }
}

/// Parses `ctrl+shift+t` into the keys to hold, in order.
pub fn parse_combo(combo: &str) -> Result<Vec<Key>, String> {
    combo
        .split('+')
        .map(|name| {
            named(&name.trim().to_lowercase()).ok_or_else(|| {
                format!("unknown key {name:?} in {combo:?}, use names like ctrl, shift, alt, super, Return, Escape, Tab, F5, Page_Down, plus, a")
            })
        })
        .collect()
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
        "minus" => ('-' as u32, 0x0C),
        _ => return function_key(name).or_else(|| us_layout(name)),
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

/// Shortcuts need physical keys, and RDP sessions are opened with a US keyboard layout.
fn us_layout(name: &str) -> Option<Key> {
    const ROWS: [(u16, &str); 4] =
        [(0x02, "1234567890-="), (0x10, "qwertyuiop[]"), (0x1E, "asdfghjkl;'`"), (0x2B, "\\zxcvbnm,./")];
    let mut chars = name.chars();
    let (c, None) = (chars.next()?, chars.next()) else { return None };
    ROWS.iter().find_map(|(first, row)| {
        let scancode = first + row.find(c)? as u16;
        Some(Key::Physical { keysym: c as u32, scancode })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos() {
        let key = |keysym, scancode| Key::Physical { keysym, scancode };
        assert_eq!(parse_combo("ctrl+c"), Ok(vec![key(0xFFE3, 0x1D), key('c' as u32, 0x2E)]));
        assert_eq!(parse_combo("Alt+F4"), Ok(vec![key(0xFFE9, 0x38), key(0xFFC1, 0x3E)]));
        assert_eq!(parse_combo("F12"), Ok(vec![key(0xFFC9, 0x58)]));
        assert_eq!(parse_combo("/"), Ok(vec![key('/' as u32, 0x35)]));
        assert!(parse_combo("ctrl+").is_err());
        assert!(parse_combo("nope").is_err());
        assert_eq!(Key::typing('ä').keysym(), 0xE4);
        assert_eq!(Key::typing('€').keysym(), 0x0100_20AC);
    }
}

//! keys.rs
//! Virtual key to character for the pairs that compose Japanese. It assumes the
//! US (QWERTY) layout, as `vk.rs` does for Telex.

/// The character a key produces on the US layout, or None for keys that
/// don't type a character (arrows, F-keys, modifiers...).
pub fn to_char(vk: u16, shift: bool, caps: bool) -> Option<char> {
    let pick = |plain: char, shifted: char| Some(if shift { shifted } else { plain });
    match vk {
        0x41..=0x5A => {
            let c = vk as u8 as char;
            Some(if shift ^ caps { c } else { c.to_ascii_lowercase() })
        }
        0x30..=0x39 => {
            let i = (vk - 0x30) as usize;
            pick(vk as u8 as char, b")!@#$%^&*("[i] as char)
        }
        // Numpad with Num Lock on.
        0x60..=0x69 => Some((b'0' + (vk - 0x60) as u8) as char),
        0x6A => Some('*'),
        0x6B => Some('+'),
        0x6D => Some('-'),
        0x6E => Some('.'),
        0x6F => Some('/'),
        0xBA => pick(';', ':'),
        0xBB => pick('=', '+'),
        0xBC => pick(',', '<'),
        0xBD => pick('-', '_'),
        0xBE => pick('.', '>'),
        0xBF => pick('/', '?'),
        0xC0 => pick('`', '~'),
        0xDB => pick('[', '{'),
        0xDC => pick('\\', '|'),
        0xDD => pick(']', '}'),
        0xDE => pick('\'', '"'),
        _ => None,
    }
}

/// Shift, Ctrl and Caps Lock: pressing one alone never ends a composition. Alt
/// does, like the Win key: text sent while Alt is held arrives as menu keys.
pub fn is_plain_modifier(vk: u16) -> bool {
    matches!(vk, 0x10 | 0x11 | 0x14 | 0xA0..=0xA3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_follow_shift_and_caps() {
        assert_eq!(to_char(0x41, false, false), Some('a'));
        assert_eq!(to_char(0x41, true, false), Some('A'));
        assert_eq!(to_char(0x41, false, true), Some('A'));
        assert_eq!(to_char(0x41, true, true), Some('a'));
    }

    #[test]
    fn digits_and_symbols() {
        assert_eq!(to_char(0x31, false, false), Some('1'));
        assert_eq!(to_char(0x31, true, false), Some('!'));
        assert_eq!(to_char(0x30, true, false), Some(')'));
        assert_eq!(to_char(0xBE, false, false), Some('.'));
        assert_eq!(to_char(0xBF, true, false), Some('?'));
        assert_eq!(to_char(0xDE, false, false), Some('\''));
        assert_eq!(to_char(0x25, false, false), None); // left arrow
    }

    #[test]
    fn modifiers() {
        assert!(is_plain_modifier(0x10));
        assert!(is_plain_modifier(0xA2));
        assert!(!is_plain_modifier(0x5B)); // Win and Alt commit
        assert!(!is_plain_modifier(0xA4));
    }
}

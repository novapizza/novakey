//! Keys of the standard Korean keyboard (2-beolsik) to Hangul, and back.
//!
//! Letters combine by fixed rules, so the same keys always give the same text:
//! consonant + vowel (+ final). A final goes to the next syllable when a vowel
//! follows it: 안 + ㅏ is 아나.

/// Consonants that start a syllable, in Unicode order, with their keys.
const INITIALS: [(char, &str); 19] = [
    ('ㄱ', "r"), ('ㄲ', "R"), ('ㄴ', "s"), ('ㄷ', "e"), ('ㄸ', "E"), ('ㄹ', "f"), ('ㅁ', "a"), ('ㅂ', "q"), ('ㅃ', "Q"), ('ㅅ', "t"),
    ('ㅆ', "T"), ('ㅇ', "d"), ('ㅈ', "w"), ('ㅉ', "W"), ('ㅊ', "c"), ('ㅋ', "z"), ('ㅌ', "x"), ('ㅍ', "v"), ('ㅎ', "g"),
];
const VOWELS: [(char, &str); 21] = [
    ('ㅏ', "k"), ('ㅐ', "o"), ('ㅑ', "i"), ('ㅒ', "O"), ('ㅓ', "j"), ('ㅔ', "p"), ('ㅕ', "u"), ('ㅖ', "P"), ('ㅗ', "h"), ('ㅘ', "hk"),
    ('ㅙ', "ho"), ('ㅚ', "hl"), ('ㅛ', "y"), ('ㅜ', "n"), ('ㅝ', "nj"), ('ㅞ', "np"), ('ㅟ', "nl"), ('ㅠ', "b"), ('ㅡ', "m"), ('ㅢ', "ml"),
    ('ㅣ', "l"),
];
/// Final 0 is none.
const FINALS: [(char, &str); 28] = [
    ('\0', ""), ('ㄱ', "r"), ('ㄲ', "R"), ('ㄳ', "rt"), ('ㄴ', "s"), ('ㄵ', "sw"), ('ㄶ', "sg"), ('ㄷ', "e"), ('ㄹ', "f"), ('ㄺ', "fr"),
    ('ㄻ', "fa"), ('ㄼ', "fq"), ('ㄽ', "ft"), ('ㄾ', "fx"), ('ㄿ', "fv"), ('ㅀ', "fg"), ('ㅁ', "a"), ('ㅂ', "q"), ('ㅄ', "qt"), ('ㅅ', "t"),
    ('ㅆ', "T"), ('ㅇ', "d"), ('ㅈ', "w"), ('ㅊ', "c"), ('ㅋ', "z"), ('ㅌ', "x"), ('ㅍ', "v"), ('ㅎ', "g"),
];

/// How many syllables Unicode has: 가 to 힣.
pub const SYLLABLES: usize = 19 * 21 * 28;
const FIRST: u32 = 0xAC00;

/// One character of Hangul text and the keys that typed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unit {
    pub start: usize,
    pub end: usize,
    pub kind: UnitKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitKind {
    /// Indexes into the letter tables; final 0 is none.
    Syllable { initial: u8, vowel: u8, last: u8 },
    /// A letter on its own: ㅋ, ㅠ, or a syllable just begun.
    Letter(char),
}

impl Unit {
    pub fn char(&self) -> char {
        match self.kind {
            UnitKind::Letter(c) => c,
            UnitKind::Syllable { initial, vowel, last } => syllable(syllable_id(initial, vowel, last)),
        }
    }
}

pub fn syllable_id(initial: u8, vowel: u8, last: u8) -> u32 {
    (initial as u32 * 21 + vowel as u32) * 28 + last as u32
}

/// The syllable with this id, 0 to `SYLLABLES`.
pub fn syllable(id: u32) -> char {
    char::from_u32(FIRST + id).unwrap_or('\u{FFFD}')
}

pub fn id_of(c: char) -> Option<u32> {
    (c as u32).checked_sub(FIRST).filter(|&i| i < SYLLABLES as u32)
}

/// Whether the keyboard has another letter on Shift + this key.
pub fn has_shift(c: char) -> bool {
    matches!(c.to_ascii_uppercase(), 'Q' | 'W' | 'E' | 'R' | 'T' | 'O' | 'P')
}

/// Shift changes only seven keys; on the others it is the plain letter.
fn plain(key: u8) -> u8 {
    if has_shift(key as char) { key } else { key.to_ascii_lowercase() }
}

fn find<const N: usize>(table: &[(char, &str); N], keys: &[u8]) -> Option<u8> {
    let same = |k: &str| k.len() == keys.len() && k.bytes().zip(keys).all(|(a, &b)| a == plain(b));
    table.iter().position(|(_, k)| same(k)).map(|i| i as u8)
}

fn is_vowel(key: u8) -> bool {
    find(&VOWELS, &[key]).is_some()
}

/// The longest of two keys or one that `table` has at `at`.
fn longest<const N: usize>(table: &[(char, &str); N], keys: &[u8], at: usize) -> Option<(u8, usize)> {
    [2, 1].into_iter().find_map(|n| Some((find(table, keys.get(at..at + n)?)?, n)))
}

/// Read letters a-z, A-Z as typed on the Korean keyboard.
pub fn read(keys: &str) -> Vec<Unit> {
    let keys = keys.as_bytes();
    let mut units = Vec::with_capacity(keys.len() / 2 + 1);
    let mut at = 0;
    while at < keys.len() {
        let start = at;
        let initial = find(&INITIALS, &keys[at..at + 1]);
        let vowel = longest(&VOWELS, keys, at + initial.is_some() as usize);
        at += initial.is_some() as usize;
        let kind = match (initial, vowel) {
            (Some(initial), Some((vowel, n))) => {
                at += n;
                // The last consonant before a vowel starts the next syllable.
                let free = keys[at..].iter().take(3).take_while(|&&k| !is_vowel(k)).count();
                let free = free - (free < 3 && at + free < keys.len()) as usize;
                let last = longest(&FINALS, &keys[..at + free], at).map_or(0, |(last, n)| {
                    at += n;
                    last
                });
                UnitKind::Syllable { initial, vowel, last }
            }
            (Some(initial), None) => UnitKind::Letter(INITIALS[initial as usize].0),
            (None, Some((vowel, n))) => {
                at += n;
                UnitKind::Letter(VOWELS[vowel as usize].0)
            }
            // Not a letter at all.
            (None, None) => {
                at += 1;
                UnitKind::Letter(keys[start] as char)
            }
        };
        units.push(Unit { start, end: at, kind });
    }
    units
}

/// `read`, as text.
pub fn text(keys: &str) -> String {
    read(keys).iter().map(Unit::char).collect()
}

/// The keys that type `text`; anything but Hangul stays as it is.
pub fn keys_of(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if let Some(id) = id_of(c) {
            out += INITIALS[(id / (21 * 28)) as usize].1;
            out += VOWELS[(id / 28 % 21) as usize].1;
            out += FINALS[(id % 28) as usize].1;
        } else {
            let letter = INITIALS.iter().chain(&VOWELS).chain(&FINALS[1..]).find(|(l, _)| *l == c);
            match letter {
                Some((_, keys)) => out += keys,
                None => out.push(c),
            }
        }
    }
    out
}

/// What the last syllable can still become with more keys: the vowels that
/// start with this one, or the finals.
pub(super) fn longer_vowels(vowel: u8) -> impl Iterator<Item = u8> {
    let keys = VOWELS[vowel as usize].1;
    (0..21u8).filter(move |&v| VOWELS[v as usize].1.starts_with(keys))
}

pub(super) fn longer_finals(last: u8) -> impl Iterator<Item = u8> {
    let keys = FINALS[last as usize].1;
    (0..28u8).filter(move |&f| FINALS[f as usize].1.starts_with(keys))
}

/// A final split into what stays and the initial that a vowel would take along.
pub(super) fn split_final(last: u8) -> Option<(u8, u8)> {
    let keys = FINALS[last as usize].1.as_bytes();
    let (&moves, stays) = keys.split_last()?;
    Some((find(&FINALS, stays)?, find(&INITIALS, &[moves])?))
}

/// The initial with this letter.
pub(super) fn initial_of(letter: char) -> Option<u8> {
    INITIALS.iter().position(|(l, _)| *l == letter).map(|i| i as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_syllable_can_be_typed() {
        for id in 0..SYLLABLES as u32 {
            let c = syllable(id).to_string();
            assert_eq!(text(&keys_of(&c)), c);
        }
    }

    /// Any syllable before any other: 28 x 19 ways for them to meet.
    #[test]
    fn every_pair_of_syllables_stays_apart() {
        for id in 0..SYLLABLES as u32 {
            for initial in 0..19 {
                let (last, next) = (FINALS[(id % 28) as usize].1, INITIALS[initial as usize].1);
                let both = format!("{}{}", syllable(id), syllable(syllable_id(initial, 0, 0)));
                assert_eq!(text(&keys_of(&both)), both, "{last}|{next}");
            }
        }
    }

    #[test]
    fn typing_moves_finals_along() {
        let steps = |keys: &str| (1..=keys.len()).map(|n| text(&keys[..n])).collect::<Vec<_>>().join(" ");
        assert_eq!(steps("dksk"), "ㅇ 아 안 아나");
        assert_eq!(steps("ekfrdl"), "ㄷ 다 달 닭 닭ㅇ 닭이");
        assert_eq!(steps("ekfrl"), "ㄷ 다 달 닭 달기");
        assert_eq!(steps("djqtdj"), "ㅇ 어 업 없 없ㅇ 없어");
        assert_eq!(steps("rhkwp"), "ㄱ 고 과 괒 과제");
        assert_eq!(steps("Qkfl"), "ㅃ 빠 빨 빠리");
        assert_eq!(text("dkssudgktpdy"), "안녕하세요");
        assert_eq!(text("dlTek"), "있다");
        assert_eq!(text("gkEj"), "하떠"); // ㄸ is no final
    }

    #[test]
    fn letters_alone() {
        assert_eq!(text("zzz"), "ㅋㅋㅋ");
        assert_eq!(text("bb"), "ㅠㅠ");
        assert_eq!(text("rt"), "ㄱㅅ");
        assert_eq!(text("hello"), "ㅗ디ㅣㅐ");
        assert_eq!(text("DkSsud"), "안녕"); // Shift means nothing there
        assert_eq!(text(""), "");
    }

    #[test]
    fn units_cover_the_keys() {
        for keys in ["dkssudgktpdy", "hello", "ekfrl", "zzgkgk", "Tqkfa"] {
            let units = read(keys);
            assert_eq!(units.first().unwrap().start, 0);
            assert!(units.windows(2).all(|w| w[0].end == w[1].start));
            assert_eq!(units.last().unwrap().end, keys.len());
        }
    }
}

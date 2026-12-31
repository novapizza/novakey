//! What the Korean pair knows about both languages, as probabilities: how
//! likely keys are as Korean, and how likely they are as an English word.
//! Costs are -ln(probability), so the two can be compared directly.

use std::collections::HashMap;
use std::io;

use super::hangul::{self, Unit, UnitKind};
use crate::lm::{FxBuild, Lm};

/// Ids after the syllables.
pub const SPACE: u32 = hangul::SYLLABLES as u32;
pub const ENGLISH: u32 = SPACE + 1;
pub const NUMBER: u32 = SPACE + 2;
pub const LETTER: u32 = SPACE + 3;
pub const IDS: usize = SPACE as usize + 4;

/// Letters people type alone in chats. Each is about as likely as a common word.
const CHAT: &[&str] = &["ㅇㅇ", "ㅇㅋ", "ㄴㄴ", "ㄱㄱ", "ㄱㅅ", "ㅈㅅ", "ㅊㅋ", "ㅎㅇ", "ㅂㅂ", "ㄷㄷ", "ㅇㅈ", "ㅇㄷ", "ㄹㅇ", "ㅁㄹ", "ㅅㄱ", "ㄱㅊ"];
const CHAT_COST: f32 = 8.0;
/// The same letter again: ㅋㅋㅋ.
const REPEAT_COST: f32 = 0.7;
/// A letter alone that repeats (ㅋㅋ, ㅎㅎ, ㅠㅠ), and one that is just wrong.
const LAUGH_COST: f32 = 6.0;
const STRAY_COST: f32 = 13.0;

/// Syllable triples, pairs and counts from Korean text, one word at a time.
/// Stored as an `Lm` whose `skip` map holds the triples (see `triple`).
pub struct Syllables {
    lm: Lm,
    /// How many different syllables follow a syllable, and a pair of them.
    after: Vec<u32>,
    after_pair: HashMap<u64, (u32, u32), FxBuild>,
}

pub fn pair(a: u32, b: u32) -> u64 {
    (a as u64) << 32 | b as u64
}

/// `b` and `c` after `a`, sorted by the first two so the file stays small.
pub fn triple(a: u32, b: u32, c: u32) -> u64 {
    (a as u64) << 46 | (b as u64) << 32 | c as u64
}

impl Syllables {
    pub fn new(lm: Lm) -> io::Result<Syllables> {
        let known = |k: u64| (k as u32 as usize) < IDS && ((k >> 32) as usize) < IDS;
        if lm.uni.len() != IDS || !lm.bi.keys().all(|&k| known(k)) || !lm.skip.keys().all(|&k| (k as u32 as usize) < IDS) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not a Korean model"));
        }
        let mut after = vec![0; IDS];
        for k in lm.bi.keys() {
            after[(k >> 32) as usize] += 1;
        }
        let mut after_pair: HashMap<u64, (u32, u32), FxBuild> = HashMap::default();
        for (k, &n) in &lm.skip {
            let e = after_pair.entry(k >> 32).or_default();
            *e = (e.0 + n, e.1 + 1);
        }
        Ok(Syllables { lm, after, after_pair })
    }

    /// Probability of `c` after `a`, `b` (Witten-Bell smoothing).
    fn p(&self, a: u32, b: u32, c: u32) -> f32 {
        let one = (self.lm.uni[c as usize] as f32 + 0.02) / (self.lm.total as f32 + 0.02 * IDS as f32);
        let seen = |map: &HashMap<u64, u32, FxBuild>, k: u64| *map.get(&k).unwrap_or(&0) as f32;
        let (n, kinds) = (self.lm.uni[b as usize] as f32, self.after[b as usize] as f32 + 0.5);
        let two = (seen(&self.lm.bi, pair(b, c)) + kinds * one) / (n + kinds);
        match self.after_pair.get(&((a as u64) << 14 | b as u64)) {
            Some(&(n, kinds)) => (seen(&self.lm.skip, triple(a, b, c)) + kinds as f32 * two) / (n + kinds) as f32,
            None => two,
        }
    }

    /// All syllables that start with this one, which may get more keys.
    fn p_open(&self, a: u32, b: u32, initial: u8, vowel: u8, last: u8) -> f32 {
        let id = hangul::syllable_id;
        if last == 0 {
            return hangul::longer_vowels(vowel).flat_map(|v| (0..28).map(move |f| id(initial, v, f))).map(|c| self.p(a, b, c)).sum();
        }
        let stays: f32 = hangul::longer_finals(last).map(|f| self.p(a, b, id(initial, vowel, f))).sum();
        let moves = hangul::split_final(last).map_or(0.0, |(f, next)| {
            let c = id(initial, vowel, f);
            self.p(a, b, c) * self.p_initial(b, c, next)
        });
        stays + moves
    }

    /// Any syllable that starts with this consonant.
    fn p_initial(&self, a: u32, b: u32, initial: u8) -> f32 {
        (0..21 * 28).map(|i| self.p(a, b, initial as u32 * 21 * 28 + i)).sum()
    }

    /// Cost of `units` after `before` (a space, English or a number). `open`:
    /// the word may go on.
    pub fn cost(&self, before: u32, units: &[Unit], open: bool) -> f32 {
        let letter = |u: &Unit| if let UnitKind::Letter(c) = u.kind { Some(c) } else { None };
        let (mut a, mut b) = (SPACE, before);
        let mut cost = 0.0;
        let mut i = 0;
        while let Some(unit) = units.get(i) {
            let last_open = open && i + 1 == units.len();
            let (id, c, n) = match unit.kind {
                UnitKind::Syllable { initial, vowel, last } => {
                    let id = hangul::syllable_id(initial, vowel, last);
                    let p = if last_open { self.p_open(a, b, initial, vowel, last) } else { self.p(a, b, id) };
                    (id, -p.ln(), 1)
                }
                UnitKind::Letter(l) => {
                    let run: String = units[i..].iter().map_while(letter).collect();
                    let n = run.chars().count();
                    let same = run.chars().take_while(|&c| c == l).count();
                    let begun = hangul::initial_of(l).filter(|_| last_open);
                    if let Some(initial) = begun {
                        (LETTER, -self.p_initial(a, b, initial).ln(), 1)
                    } else if same >= 2 && matches!(l, 'ㅋ' | 'ㅎ' | 'ㅠ' | 'ㅜ' | 'ㅡ') {
                        (LETTER, LAUGH_COST + REPEAT_COST * same as f32, same)
                    } else if i == 0 && n == units.len() && CHAT.contains(&run.as_str()) {
                        (LETTER, CHAT_COST, n)
                    } else {
                        (LETTER, STRAY_COST, 1)
                    }
                }
            };
            cost += c;
            (a, b) = (b, id);
            i += n;
        }
        if !open && b != LETTER {
            cost -= self.p(a, b, SPACE).ln();
        }
        cost
    }
}

/// English words with their counts, and a model of letters for the others.
pub struct Words {
    /// Sorted, with the number of uses of all words up to here.
    words: Vec<(Box<str>, u64)>,
    /// How often each letter follows two others; 26 is the edge of a word.
    letters: Vec<f32>,
    /// The most used words: to, so, and. They hold English sentences together
    /// and hardly ever stand alone among Korean.
    small: Vec<Box<str>>,
}

const SMALL: usize = 100;

/// Share of English words that are not in the list.
const UNKNOWN: f32 = 0.002;
/// How often a workplace word counts, at least.
const EXTRA_COUNT: u64 = 150;

impl Words {
    /// `list`: "word count" lines. `extra`: words that count as common.
    pub fn new(list: &str, extra: &str) -> Words {
        let mut counts: HashMap<String, u64> = HashMap::new();
        let rows = |text: &str| -> Vec<String> {
            text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_lowercase).collect()
        };
        for row in rows(list) {
            let (word, n) = row.split_once(' ').unwrap_or((&row, "1"));
            if word.bytes().all(|b| b.is_ascii_lowercase()) {
                counts.insert(word.to_string(), n.parse().unwrap_or(1));
            }
        }
        for word in rows(extra) {
            let n = counts.entry(word).or_default();
            *n = (*n).max(EXTRA_COUNT);
        }
        // The list has only a and i, but people write K님 and plan B.
        for c in 'a'..='z' {
            counts.entry(c.to_string()).or_insert(EXTRA_COUNT);
        }
        let mut words: Vec<(Box<str>, u64)> = counts.into_iter().map(|(w, n)| (w.into(), n)).collect();
        words.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let small = words.iter().take(SMALL).map(|w| w.0.clone()).collect();
        words.sort_unstable();
        let mut letters = vec![0.0f32; 27 * 27 * 27];
        for (word, _) in &words {
            let (mut a, mut b) = (26, 26);
            for c in word.bytes().map(|c| (c - b'a') as usize).chain([26]) {
                letters[(a * 27 + b) * 27 + c] += 1.0;
                (a, b) = (b, c);
            }
        }
        for next in letters.chunks_mut(27) {
            let total: f32 = next.iter().sum();
            next.iter_mut().for_each(|n| *n = (*n + 0.5) / (total + 0.5 * 27.0));
        }
        let mut sum = 0;
        for w in &mut words {
            sum += w.1;
            w.1 = sum;
        }
        Words { words, letters, small }
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Whether the list has `word` (lowercase).
    pub fn has(&self, word: &str) -> bool {
        self.words.binary_search_by(|(w, _)| (**w).cmp(word)).is_ok()
    }

    fn uses(&self, from: usize, to: usize) -> f32 {
        let up_to = |i: usize| if i == 0 { 0 } else { self.words[i - 1].1 };
        (up_to(to) - up_to(from)) as f32 / up_to(self.words.len()).max(1) as f32
    }

    /// Whether `word` (lowercase) is one of the most used.
    pub fn is_small(&self, word: &str) -> bool {
        self.small.iter().any(|w| **w == *word)
    }

    /// Cost of these lowercase letters as a word, or with `open` as the start
    /// of any word.
    pub fn cost(&self, letters: &str, open: bool) -> f32 {
        let from = self.words.partition_point(|(w, _)| **w < *letters);
        let n = self.words[from..].partition_point(|(w, _)| if open { w.starts_with(letters) } else { **w == *letters });
        let (mut a, mut b, mut p) = (26, 26, 1.0f32);
        for c in letters.bytes().map(|c| (c - b'a') as usize).chain((!open).then_some(26)) {
            p *= self.letters[(a * 27 + b) * 27 + c];
            (a, b) = (b, c);
        }
        -((1.0 - UNKNOWN) * self.uses(from, from + n) + UNKNOWN * p.max(1e-30)).ln()
    }
}

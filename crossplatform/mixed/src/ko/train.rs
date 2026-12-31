//! Builds the Korean model from sentences, and tests from sentences.

use std::collections::HashMap;

use super::hangul;
use super::model::{pair, triple, ENGLISH, IDS, LETTER, NUMBER, SPACE};
use crate::{viet, Lm};

/// What follows an English word, and how often in a thousand. Sentences with
/// English in them are too rare to learn this from.
const ENDINGS: &[(&str, u32)] = &[
    ("을", 60), ("를", 90), ("이", 60), ("가", 60), ("은", 40), ("는", 60), ("에", 70), ("에서", 50), ("의", 30), ("로", 50), ("으로", 40),
    ("와", 15), ("과", 12), ("랑", 8), ("이랑", 5), ("도", 30), ("만", 15), ("까지", 8), ("부터", 6), ("보다", 4), ("처럼", 4), ("나", 5), ("이나", 5),
    ("하고", 15), ("하는", 12), ("하면", 12), ("해서", 12), ("해", 12), ("해요", 8), ("해주세요", 15), ("했습니다", 15), ("했어요", 12), ("합니다", 12),
    ("할", 8), ("한", 12), ("하기", 6), ("하지", 4), ("하세요", 5), ("했는데", 6), ("할게요", 8), ("할까요", 5), ("된", 5), ("되면", 4), ("됐어요", 5), ("돼요", 3),
    ("입니다", 15), ("이에요", 6), ("예요", 6), ("인데", 6), ("인데요", 4), ("이고", 5), ("이라", 4), ("이라고", 4), ("라고", 6), ("인", 5), ("이면", 4), ("인지", 4),
    ("팀", 5), ("용", 3), ("별", 2), ("쪽", 3), ("님", 8), ("들", 6), ("들이", 2), ("들을", 2), ("에는", 5), ("에도", 4), ("에서는", 3), ("에서도", 2), ("한테", 5), ("께", 2),
];
/// The endings together weigh this many words.
const ENDINGS_WEIGHT: u32 = 3;
/// How often a word of `ko_extra.txt` counts.
const EXTRA_WEIGHT: u32 = 5;

/// The words of a sentence as model ids. Marks end a word.
fn words(sentence: &str) -> Vec<Vec<u32>> {
    let mut all = Vec::new();
    let mut word: Vec<u32> = Vec::new();
    for c in sentence.chars().chain([' ']) {
        let id = match c {
            _ if hangul::id_of(c).is_some() => hangul::id_of(c).unwrap(),
            _ if c.is_ascii_alphabetic() => ENGLISH,
            _ if c.is_ascii_digit() => NUMBER,
            '\u{3131}'..='\u{318E}' => LETTER,
            _ => {
                if !word.is_empty() {
                    all.push(std::mem::take(&mut word));
                }
                continue;
            }
        };
        // A whole English word or number is one.
        if !(id >= ENGLISH && word.last() == Some(&id)) {
            word.push(id);
        }
    }
    all
}

/// Count syllables, pairs and triples. Pairs of words are not counted.
/// `extra`: more words.
pub fn train<'a>(sentences: impl Iterator<Item = &'a str>, extra: &str) -> Lm {
    let mut lm = Lm { uni: vec![0; IDS], total: 0, bi: HashMap::default(), skip: HashMap::default(), sentences: 0 };
    let count = |lm: &mut Lm, word: &[u32], n: u32| {
        let (mut a, mut b) = (SPACE, SPACE);
        lm.uni[SPACE as usize] += n;
        for &c in word.iter().chain([&SPACE]) {
            // English and numbers come from their own models, but what comes
            // after them starts like a word does: the model asks for (space, them).
            *lm.bi.entry(pair(b, c)).or_default() += n;
            *lm.skip.entry(triple(a, b, c)).or_default() += n;
            if c != SPACE {
                lm.uni[c as usize] += n;
                lm.total += n as u64;
            }
            (a, b) = (b, c);
        }
        lm.total += n as u64;
    };
    for sentence in sentences {
        lm.sentences += 1;
        for word in words(sentence) {
            count(&mut lm, &word, 1);
        }
    }
    for line in extra.lines().filter(|l| !l.starts_with('#')) {
        for word in words(line) {
            count(&mut lm, &word, EXTRA_WEIGHT);
        }
    }
    for (ending, n) in ENDINGS {
        let word: Vec<u32> = [ENGLISH].into_iter().chain(ending.chars().filter_map(hangul::id_of)).collect();
        count(&mut lm, &word, n * ENDINGS_WEIGHT);
    }
    lm
}

/// `sentence` with its Vietnamese as Telex keys.
fn telex(sentence: &str) -> String {
    let latin = |c: char| c.is_alphabetic() && (c.is_ascii() || viet::strip(&c.to_string()).is_ascii());
    let mut out = String::new();
    let mut rest = sentence;
    while let Some(c) = rest.chars().next() {
        let n = rest.find(|c| !latin(c)).unwrap_or(rest.len());
        let (word, after) = rest.split_at(if n == 0 { c.len_utf8() } else { n });
        rest = after;
        let lower = word.to_lowercase();
        if n == 0 || word.is_ascii() || !viet::is_syllable(&lower) {
            out += word;
            continue;
        }
        let keys = viet::to_telex(&lower);
        let capitals = word.chars().filter(|c| c.is_uppercase()).count();
        match capitals {
            0 => out += &keys,
            1 => {
                out.push(keys.as_bytes()[0].to_ascii_uppercase() as char);
                out += &keys[1..];
            }
            _ => out += &keys.to_ascii_uppercase(),
        }
    }
    out
}

/// The keys that type a sentence, `None` if it has characters the keyboard
/// doesn't.
pub fn keys_for(sentence: &str) -> Option<String> {
    let keys = hangul::keys_of(&telex(sentence));
    keys.bytes().all(|b| b == b' ' || b.is_ascii_graphic()).then_some(keys)
}

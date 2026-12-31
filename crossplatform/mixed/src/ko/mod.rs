//! English + Korean: one stream of keys on the standard Korean keyboard, and
//! no switching. Hangul follows from the keys by fixed rules (`hangul.rs`), so
//! all there is to decide is which letters are Korean and which are English:
//! `meetingdptj dksskdy` is "meeting에서 안나요".
//!
//! Every run of letters is scored as Korean, as English, and as an English word
//! with a Korean ending (`model.rs`). The languages of the runs before and
//! after it count too, so the best line as a whole wins.
//!
//! Vietnamese + Korean is the same with one more way to read a run: a syllable in
//! Telex (`vi.rs`). English words among it stay as typed.
//!
//! This shares only file formats and `UserDict` with the Japanese engine.

pub mod hangul;
pub mod model;
pub mod train;
pub mod vi;

use std::fs;
use std::io;
use std::path::Path;

use crate::{Lm, UserDict};
use hangul::Unit;
use vi::Telex;
use model::{Syllables, Words, ENGLISH, NUMBER, SPACE};

/// Files of the Korean pack.
pub const MODEL_FILE: &str = "ko/ko.lm";
pub const WORDS_FILE: &str = "en_words.txt";
pub const EXTRA_FILE: &str = "en_extra.txt";

const UNITS: &[&str] = &["g", "kg", "mg", "m", "cm", "mm", "km", "L", "ml", "KB", "MB", "GB", "TB", "ms", "am", "pm", "x", "px", "k"];

/// How a run of letters is read. Byte offsets count from its start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    Korean,
    English,
    /// This much English, then a Korean ending: meeting에서.
    Ending(usize),
    /// This much Korean, then English: 신규API.
    Starting(usize),
    /// A Vietnamese syllable, in the Vietnamese + Korean pair only.
    Vietnamese,
    /// This much Vietnamese, then a Korean ending: Nội에서.
    VietnameseEnding(usize),
}

/// A run of letters in the keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub start: usize,
    pub end: usize,
    pub reading: Reading,
    pub text: String,
}

const CLASSES: usize = 4;

/// A Vietnamese syllable that costs more is rare: about 1 in 8000 words.
const RARE: f32 = 9.0;

/// All in the unit of the models: 1 is a factor of e.
#[derive(Clone, Debug)]
pub struct Params {
    /// `next[a][b]`: a run read as `b` after one read as `a`. In order: Korean,
    /// English, Korean and another, Vietnamese; and first the start of the line.
    pub next: [[f32; CLASSES]; CLASSES + 1],
    /// A word like "to" with no English next to it, or with a Korean ending.
    pub small: f32,
    /// The same word after English: 내 새 is not "so to".
    pub small_chain: f32,
    /// Korean before English in one run.
    pub starting: f32,
    /// English written in capitals only, with one at the start, or any other way.
    pub capitals: [f32; 3],
    /// Shift on a key where it changes nothing in Korean.
    pub idle_shift: f32,
    /// Korean right next to ' _ @ and the like, or to a dot (main.rs).
    pub glued: [f32; 2],
    /// The other language after a hyphen: co-founder, Mapo-gu.
    pub hyphen: f32,
    /// Vietnamese on either side of one: Ji-hoon.
    pub hyphen_vietnamese: f32,
    /// Vietnamese in capitals only (UX is not Ũ), and a rare syllable that is
    /// also an English word (docs is not dóc).
    pub doubtful: f32,
    /// What a pick by the user is worth.
    pub learned: f32,
    /// And what such a pick costs at most, however odd the word.
    pub taught: f32,
    /// A unit right after a number: 500g, 3pm.
    pub unit: f32,
    /// One capital with a Korean ending: A는, K님.
    pub letter: f32,
}

fn costs(shares: [[f32; CLASSES]; CLASSES + 1]) -> [[f32; CLASSES]; CLASSES + 1] {
    shares.map(|row| row.map(|p| -p.ln()))
}

impl Params {
    /// With Vietnamese: every syllable is a word, so one is mostly followed by another.
    fn vietnamese() -> Params {
        Params {
            next: costs([
                [0.40, 0.12, 0.05, 0.43],
                [0.80, 0.06, 0.04, 0.10],
                [0.10, 0.62, 0.04, 0.24],
                [0.68, 0.08, 0.07, 0.17],
                [0.05, 0.07, 0.02, 0.86],
            ]),
            ..Params::default()
        }
    }
}

impl Default for Params {
    fn default() -> Self {
        Params {
            next: costs([[0.80, 0.15, 0.05, 0.0], [0.88, 0.07, 0.05, 0.0], [0.25, 0.68, 0.07, 0.0], [0.85, 0.09, 0.06, 0.0], [0.0; 4]]),
            small: 6.0,
            small_chain: 2.0,
            starting: 9.0,
            capitals: [2.0, 1.5, 7.0],
            idle_shift: 6.0,
            glued: [14.0, 5.0],
            hyphen: 7.0,
            hyphen_vietnamese: 10.0,
            doubtful: 3.0,
            learned: 9.0,
            taught: 1.0,
            unit: 1.5,
            letter: 6.0,
        }
    }
}

pub struct Korean {
    syllables: Syllables,
    words: Words,
    /// `None` for English + Korean.
    pub telex: Option<Telex>,
    pub params: Params,
    pub user: UserDict,
}

/// Which row and column of `Params::next` a reading belongs to.
fn class(reading: Reading) -> usize {
    match reading {
        Reading::Korean => 0,
        Reading::English => 1,
        Reading::Ending(_) | Reading::Starting(_) | Reading::VietnameseEnding(_) => 2,
        Reading::Vietnamese => 3,
    }
}

/// The whole text of `keys` once its runs are read.
pub fn line(keys: &str, runs: &[Run]) -> String {
    let mut text = String::with_capacity(keys.len() * 2);
    let mut at = 0;
    for run in runs {
        text += &keys[at..run.start];
        text += &run.text;
        at = run.end;
    }
    text + &keys[at..]
}

/// The runs of letters in `keys`, as byte ranges.
pub fn runs(keys: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut start = None;
    for (i, c) in keys.char_indices().chain([(keys.len(), ' ')]) {
        match (c.is_ascii_alphabetic(), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                found.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    found
}

impl Korean {
    /// `dir`: the pack's folder.
    pub fn load(dir: &Path) -> io::Result<Korean> {
        let lm = Lm::load(&dir.join(MODEL_FILE))?;
        let read = |file: &str| fs::read_to_string(dir.join(file));
        Korean::new(lm, &read(WORDS_FILE)?, &read(EXTRA_FILE)?)
    }

    /// Vietnamese + Korean. `vi`: the folder with the Vietnamese data.
    pub fn load_with_vietnamese(dir: &Path, vi: &Path) -> io::Result<Korean> {
        let telex = Some(Telex::load(vi)?);
        Ok(Korean { telex, params: Params::vietnamese(), ..Korean::load(dir)? })
    }

    pub fn new(lm: Lm, words: &str, extra: &str) -> io::Result<Korean> {
        let words = Words::new(words, extra);
        if words.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "no English words"));
        }
        Ok(Korean { syllables: Syllables::new(lm)?, words, telex: None, params: Params::default(), user: UserDict::new() })
    }

    /// The text of `keys` under this reading.
    pub fn text(&self, keys: &str, reading: Reading) -> String {
        let vietnamese = |keys: &str| self.telex.as_ref().map_or_else(|| keys.to_string(), |t| t.text(keys));
        match reading {
            Reading::Korean => hangul::text(keys),
            Reading::English => keys.to_string(),
            Reading::Vietnamese => vietnamese(keys),
            Reading::Ending(at) => format!("{}{}", &keys[..at], hangul::text(&keys[at..])),
            Reading::Starting(at) => format!("{}{}", hangul::text(&keys[..at]), &keys[at..]),
            Reading::VietnameseEnding(at) => vietnamese(&keys[..at]) + &hangul::text(&keys[at..]),
        }
    }

    /// Read `keys`. What is not a letter stays as typed and is in no run.
    /// `locks`: runs, by their start, that are already decided. A run at the
    /// very end may still go on.
    pub fn convert(&self, keys: &str, locks: &[(usize, Reading)]) -> Vec<Run> {
        let runs = runs(keys);
        // Best cost and way back for each class of each run.
        let mut best: Vec<[(f32, Reading, usize); CLASSES]> = Vec::with_capacity(runs.len());
        let mut small = false;
        // The syllable without marks, if the run can be one.
        let mut syllable = None;
        for (i, &(start, end)) in runs.iter().enumerate() {
            let mut now = [(f32::INFINITY, Reading::English, 0); CLASSES];
            let lock = locks.iter().find(|l| l.0 == start).map(|l| l.1);
            self.readings(keys, start, end, lock, |reading, cost| {
                let c = class(reading);
                if cost < now[c].0 {
                    now[c] = (cost, reading, 0);
                }
            });
            let small_before = small;
            let hyphen = i > 0 && &keys[runs[i - 1].1..start] == "-";
            let syllable_before = syllable;
            syllable = self.telex.as_ref().filter(|_| end < keys.len()).and_then(|t| t.id(&keys[start..end]));
            let follows = match (&self.telex, syllable_before, syllable) {
                (Some(t), Some(a), Some(b)) if &keys[runs[i - 1].1..start] == " " => t.follows(a, b),
                _ => 0.0,
            };
            small = lock.is_none() && self.words.is_small(&keys[start..end].to_ascii_lowercase());
            for (c, slot) in now.iter_mut().enumerate() {
                // `p` was such a word itself, after no English, and now comes Korean.
                let lone = |p: usize| p == 1 && c != 1 && small_before && best[i - 1][1].2 != 1;
                // An ending is Korean, so only its start counts. Vietnamese has no
                // hyphens: Ji-hoon is no hôn.
                let changes = |p: usize| hyphen && (p == 1 && c == 0 || p == 0 && matches!(c, 1 | 2));
                let apart = |p: usize| if hyphen && (p == 3 || c == 3) { self.params.hyphen_vietnamese } else if changes(p) { self.params.hyphen } else { 0.0 };
                let next = |p: usize| self.params.next[p + 1][c] + apart(p) - if p == 3 && c == 3 { follows } else { 0.0 } + match small && c == 1 {
                    _ if lone(p) => self.params.small,
                    true if p == 1 => self.params.small_chain,
                    true => self.params.small,
                    false => 0.0,
                };
                let (before, from) = match i.checked_sub(1).map(|p| &best[p]) {
                    None => (self.params.next[0][c], usize::MAX),
                    Some(last) => (0..CLASSES).map(|p| (last[p].0 + next(p), p)).min_by(|a, b| a.0.total_cmp(&b.0)).unwrap(),
                };
                slot.0 += before;
                slot.2 = from;
            }
            best.push(now);
        }
        let mut out = Vec::with_capacity(runs.len());
        let mut at = best.last().map_or(0, |l| (0..CLASSES).min_by(|&a, &b| l[a].0.total_cmp(&l[b].0)).unwrap());
        for (i, &(start, end)) in runs.iter().enumerate().rev() {
            let (_, reading, from) = best[i][at];
            out.push(Run { start, end, reading, text: self.text(&keys[start..end], reading) });
            at = from;
        }
        out.reverse();
        out
    }

    /// `convert`, as text.
    pub fn convert_text(&self, keys: &str) -> String {
        line(keys, &self.convert(keys, &[]))
    }

    /// Every sensible reading of keys[start..end] with its cost, or only `lock`.
    fn readings(&self, keys: &str, start: usize, end: usize, lock: Option<Reading>, mut add: impl FnMut(Reading, f32)) {
        if let Some(reading) = lock {
            return add(reading, 0.0);
        }
        let run = &keys[start..end];
        let open = end == keys.len();
        let (before, after) = (keys[..start].chars().next_back(), keys[end..].chars().next());
        let before_that = keys[..start].chars().rev().nth(1);
        // it's, user_id, name@host; main.rs
        let joined = |c: Option<char>, far: Option<char>| match c {
            Some('\'') if far.is_some_and(|c| c.is_ascii_alphabetic()) => self.params.glued[0],
            Some('_' | '@' | '\\' | '#') => self.params.glued[0],
            Some('.') if far.is_some_and(|c| c.is_ascii_alphanumeric()) => self.params.glued[1],
            _ => 0.0,
        };
        let glued_before = joined(before, before_that);
        // Q3, v2: no Korean letter alone counts anything.
        let counted = run.len() == 1 && after.is_some_and(|c| c.is_ascii_digit());
        let glued_after = if counted { self.params.glued[0] } else { joined(after, keys[end..].chars().nth(1)) };
        let number = before.is_some_and(|c| c.is_ascii_digit());
        let context = if number { NUMBER } else { SPACE };

        let lower = run.to_ascii_lowercase();
        let learned = |key: &str, kind: crate::Kind| {
            let ids = self.user.lookup(key).unwrap_or_default();
            let picked = ids.iter().map(|&i| &self.user.items[i as usize]).any(|it| !it.removed && it.kind == kind);
            picked
        };
        let taught = |cost: f32, key: &str, kind: crate::Kind| if learned(key, kind) { (cost - self.params.learned).min(self.params.taught) } else { cost };
        let english = |at: usize, open: bool| taught(self.words.cost(&lower[..at], open) + self.capitals(&run[..at]), &run[..at], crate::Kind::En);

        let unit = number && UNITS.contains(&run);
        add(Reading::English, if unit { self.params.unit } else { english(run.len(), open) });
        add(Reading::Korean, taught(self.korean(run, context, open), run, crate::Kind::Ko) + glued_before.max(glued_after));
        let vietnamese = |at: usize, open: bool| {
            let (keys, cost) = (&run[..at], self.telex.as_ref()?.cost(&run[..at], open)?);
            let capitals = at > 1 && keys.bytes().all(|b| b.is_ascii_uppercase());
            let rare = !open && cost > RARE && self.words.has(&lower[..at]);
            let doubt = if capitals || rare { self.params.doubtful } else { 0.0 };
            Some(taught(cost + doubt + self.capitals(keys), keys, crate::Kind::Vi))
        };
        if let Some(cost) = vietnamese(run.len(), open) {
            add(Reading::Vietnamese, cost + glued_before.max(glued_after));
        }
        for at in 1..run.len() {
            // One letter with an ending has to be a capital: A는, B팀.
            let letter = at == 1;
            // PR is no P with a ㄲ after it.
            let syllable = |keys: &str| hangul::read(keys).first().is_some_and(|u| matches!(u.kind, hangul::UnitKind::Syllable { .. }));
            if !letter || run.as_bytes()[0].is_ascii_uppercase() && syllable(&run[1..]) {
                let small = if self.words.is_small(&lower[..at]) { self.params.small } else { 0.0 };
                let start = if letter { self.params.letter } else { small + english(at, false) };
                add(Reading::Ending(at), start + self.korean(&run[at..], ENGLISH, open) + glued_after);
            }
            if let Some(cost) = (at > 1).then(|| vietnamese(at, false)).flatten() {
                add(Reading::VietnameseEnding(at), cost + self.korean(&run[at..], ENGLISH, open) + glued_before.max(glued_after));
            }
            if run[at..].bytes().next().is_some_and(|b| b.is_ascii_uppercase()) && run.len() - at > 1 {
                let units = hangul::read(&run[..at]);
                if units.iter().all(|u| matches!(u.kind, hangul::UnitKind::Syllable { .. })) {
                    let cost = self.syllables.cost(context, &units, true) + self.idle_shift(&run[..at]);
                    let rest = self.words.cost(&lower[at..], open) + self.capitals(&run[at..]);
                    add(Reading::Starting(at), cost + rest + self.params.starting + glued_before);
                }
            }
        }
    }

    fn korean(&self, keys: &str, before: u32, open: bool) -> f32 {
        let units: Vec<Unit> = hangul::read(keys);
        self.syllables.cost(before, &units, open) + self.idle_shift(keys)
    }

    fn idle_shift(&self, keys: &str) -> f32 {
        self.params.idle_shift * keys.chars().filter(|&c| c.is_ascii_uppercase() && !hangul::has_shift(c)).count() as f32
    }

    /// Cost of how an English word is capitalised.
    fn capitals(&self, word: &str) -> f32 {
        let [all, first, mixed] = self.params.capitals;
        let n = word.bytes().filter(u8::is_ascii_uppercase).count();
        match n {
            0 => 0.0,
            _ if n == word.len() && n > 1 => all,
            1 if word.as_bytes()[0].is_ascii_uppercase() => first,
            _ => mixed,
        }
    }

    /// The other way to read this run, for a switch by hand.
    pub fn other(&self, keys: &str, run: &Run) -> Reading {
        let typed = &keys[run.start..run.end];
        if let Some(telex) = &self.telex {
            // Three ways to read it, so go round: Korean, Vietnamese, English. What
            // makes no sense is left out: "its" goes straight to ít.
            let vietnamese = telex.cost(typed, false).is_some() && telex.text(typed) != typed;
            let whole = hangul::read(typed).iter().all(|u| matches!(u.kind, hangul::UnitKind::Syllable { .. }));
            match run.reading {
                Reading::Korean if vietnamese => return Reading::Vietnamese,
                Reading::Vietnamese if vietnamese && self.words.has(&typed.to_ascii_lowercase()) => return Reading::English,
                Reading::English if vietnamese && !whole => return Reading::Vietnamese,
                _ => {}
            }
        }
        if run.reading != Reading::Korean {
            return Reading::Korean;
        }
        let mut best = (f32::INFINITY, Reading::English);
        self.readings(keys, run.start, run.end, None, |reading, cost| {
            let cost = cost + self.params.next[1][class(reading)];
            // An ending goes with a real word only.
            let word = |at: usize| self.words.has(&keys[run.start..run.start + at].to_ascii_lowercase());
            let sensible = match reading {
                Reading::Korean => false,
                Reading::Ending(at) => word(at),
                Reading::VietnameseEnding(_) => true,
                _ => true,
            };
            if sensible && cost < best.0 {
                best = (cost, reading);
            }
        });
        best.1
    }

    /// Remember that the user wants `keys` (one run) read this way.
    pub fn learn(&mut self, keys: &str, reading: Reading) {
        use crate::Kind;
        let (key, kind) = match reading {
            Reading::Korean => (keys, Kind::Ko),
            Reading::English => (keys, Kind::En),
            Reading::Vietnamese => (keys, Kind::Vi),
            Reading::Ending(at) => (&keys[..at], Kind::En),
            Reading::VietnameseEnding(at) => (&keys[..at], Kind::Vi),
            Reading::Starting(_) => return,
        };
        let text = |reading| self.text(key, reading);
        let all = [(Kind::Ko, text(Reading::Korean)), (Kind::En, key.to_string()), (Kind::Vi, text(Reading::Vietnamese))];
        let surface = all.iter().find(|t| t.0 == kind).map_or(key, |t| &t.1);
        for (_, other) in all.iter().filter(|t| t.1 != *surface) {
            self.user.forget(key, other);
        }
        self.user.record(key, surface, kind, 0, 0, 0, 1, None);
    }
}

//! Vietnamese next to Korean: how likely keys are as a syllable typed in Telex.
//! Costs are -ln(probability), like those of `model.rs`.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;

use super::model::pair;
use crate::viet::{self, TelexOptions};
use crate::Vietnamese;

/// Tones, vowel marks at once: tieengs. Tone right after the vowel: tieesng.
/// Vowel marks late: nguoiwf. How people split between them.
const ORDERS: [f32; 3] = [0.6, 0.2, 0.2];
/// Share of words with marks that people type without any: toi.
const UNMARKED: f32 = 0.15;
/// A syllable that no text had counts as this many uses.
const UNSEEN: f32 = 0.2;
/// Share of any other order of the keys. There is rarely meant to be thể.
const ODD_ORDER: f32 = 0.02;
/// Typing a mark's key again to take it back: iff is "if".
const UNDO_COST: f32 = 11.5;
/// Pairs count this many times less than a word seen this often.
const PAIR_SMOOTHING: f32 = 20.0;
const PAIR_RANGE: (f32, f32) = (-1.5, 5.0);

pub struct Telex {
    data: Vietnamese,
    /// Ways to type each syllable, sorted, with the uses of all up to here.
    typed: Vec<(Box<str>, f32)>,
    total: f32,
    pub options: TelexOptions,
}

/// The sensible ways to type `word`, in the order of `ORDERS`.
fn ways(word: &str) -> [String; 3] {
    let at_once = viet::to_telex(word);
    let (base, _) = viet::split_tone(word);
    let toned = at_once.len() > viet::to_telex(&base).len();
    let (keys, tone) = at_once.split_at(at_once.len() - toned as usize);
    let keys = keys.replace("uwow", "uow");
    let vowel = keys.rfind(|c| "aeiouyw".contains(c)).map_or(keys.len(), |i| i + 1);
    let early = format!("{}{tone}{}", &keys[..vowel], &keys[vowel..]);
    let mut late = if base.starts_with('đ') { format!("d{}", viet::strip(&base)) } else { viet::strip(&base) };
    if let Some(mark) = base.chars().find_map(|c| match c {
        'â' => Some('a'),
        'ê' => Some('e'),
        'ô' => Some('o'),
        'ă' | 'ơ' | 'ư' => Some('w'),
        _ => None,
    }) {
        late.push(mark);
    }
    late += tone;
    [at_once, early, late]
}

impl Telex {
    /// `dir`: the folder with `syllables.tsv`, `marked.tsv` and `vi.lm`.
    pub fn load(dir: &Path) -> io::Result<Telex> {
        let data = Vietnamese::load(dir)?;
        if data.marked.is_empty() || data.lm.is_none() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not the Vietnamese data"));
        }
        let mut uses: HashMap<String, f32> = HashMap::new();
        let mut marked: HashMap<String, f32> = HashMap::new();
        for (word, &n) in &data.marked {
            *marked.entry(viet::strip(word)).or_default() += n as f32;
            let ways = ways(word);
            for (keys, share) in ways.into_iter().zip(ORDERS) {
                *uses.entry(keys).or_default() += n as f32 * share * (1.0 - UNMARKED);
            }
        }
        for (plain, &id) in &data.ids {
            let n = data.counts[id as usize] as f32;
            let with_marks = marked.get(plain).copied().unwrap_or(0.0).min(n);
            *uses.entry(plain.clone()).or_default() += n - with_marks + with_marks * UNMARKED;
        }
        let mut typed: Vec<(Box<str>, f32)> = uses.into_iter().map(|(k, n)| (k.into(), n)).collect();
        typed.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let total = typed.iter().map(|t| t.1).sum();
        Ok(Telex { data, typed, total, options: TelexOptions::default() })
    }

    /// Cost of these keys as one syllable, or with `open` as the start of any.
    /// `None` if they are none.
    pub fn cost(&self, keys: &str, open: bool) -> Option<f32> {
        let lower = keys.to_ascii_lowercase();
        let from = self.typed.partition_point(|(k, _)| **k < *lower);
        let mut n: f32 = self.typed[from..].iter().take_while(|(k, _)| if open { k.starts_with(&lower) } else { **k == *lower }).map(|t| t.1).sum();
        if let Some(syllable) = viet::read(keys, self.options) {
            let word = syllable.text.to_lowercase();
            if !viet::is_syllable(&word) || viet::undoes_mark(keys, self.options) {
                return Some(UNDO_COST);
            }
            let seen = self.data.marked.get(&word).copied().unwrap_or(0) as f32;
            n = n.max(UNSEEN + if syllable.marked { seen * ODD_ORDER } else { 0.0 });
        }
        (n > 0.0).then(|| -(n / self.total).ln())
    }

    pub fn text(&self, keys: &str) -> String {
        text(keys, self.options)
    }

    /// The syllable without marks, for `follows`.
    pub fn id(&self, keys: &str) -> Option<u32> {
        self.data.ids.get(&viet::read(keys, self.options)?.plain).copied()
    }

    /// What to take off the cost of `b` because it comes after `a`.
    pub fn follows(&self, a: u32, b: u32) -> f32 {
        let Some(lm) = &self.data.lm else { return 0.0 };
        let (na, nb) = (lm.uni[a as usize] as f32, lm.uni[b as usize] as f32 + 0.5);
        let alone = nb / lm.total.max(1) as f32;
        let both = lm.bi.get(&pair(a, b)).copied().unwrap_or(0) as f32;
        (((both + PAIR_SMOOTHING * alone) / (na + PAIR_SMOOTHING)) / alone).ln().clamp(PAIR_RANGE.0, PAIR_RANGE.1)
    }

    /// The keys for the text of `keys` without its last character. A tone stays
    /// when a letter goes: tieengs is tiếng, and then tieens is tiến. `None` if
    /// no keys give that text.
    pub fn without_last(&self, keys: &str) -> Option<String> {
        let mut want = self.text(keys);
        want.pop();
        if want.is_empty() {
            return Some(want);
        }
        let mut tries = vec![keys.to_string()];
        let mut seen = HashSet::new();
        for _ in 0..3 {
            let mut next = Vec::new();
            for from in &tries {
                for i in (0..from.len()).rev() {
                    let mut fewer = from.clone();
                    fewer.remove(i);
                    if !seen.insert(fewer.clone()) {
                        continue;
                    }
                    if self.text(&fewer) == want {
                        return Some(fewer);
                    }
                    next.push(fewer);
                }
            }
            tries = next;
        }
        None
    }
}

/// Keys as a Vietnamese typist sees them, also before the syllable is whole.
fn text(keys: &str, options: TelexOptions) -> String {
    match viet::read(keys, options) {
        Some(syllable) => syllable.text,
        None => viet::in_place(keys, options).unwrap_or_else(|| keys.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_of_keys() {
        assert_eq!(ways("tiếng"), ["tieengs", "tieesng", "tienges"]);
        assert_eq!(ways("người")[1..], ["nguowif", "nguoiwf"]);
        assert_eq!(ways("là"), ["laf", "laf", "laf"]);
        // Each of them has to give the word back.
        for word in ["tiếng", "người", "được", "không", "là", "đi", "những", "việt", "mưa", "ăn"] {
            for keys in ways(word) {
                assert_eq!(viet::read(&keys, TelexOptions::default()).map(|s| s.text).as_deref(), Some(word), "{keys}");
            }
        }
    }
}

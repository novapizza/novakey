//! Vietnamese as the word language (the VN + JP pair).
//!
//! Each space-separated token is one syllable, so a Vietnamese node always
//! covers a whole token. Tokens that are neither a syllable nor romaji
//! (English terms, names, codes) get a node that keeps the keys as typed.

use super::*;
use crate::viet;
use std::collections::HashMap;
use std::io;
use std::path::Path;

/// Vietnamese tuning parameters.
#[derive(Clone, Debug)]
pub struct ViParams {
    /// Syllable cost = base + log * ln(rank + 2), rank in the frequency list.
    pub base: i32,
    pub log: f32,
    /// Rank given to a valid syllable that the frequency list doesn't have.
    pub unknown_rank: u32,
    /// Subtracted when a tone key or vowel mark was typed: Japanese romaji
    /// almost never spells a marked syllable by accident.
    pub marked_bonus: i32,
    /// Used instead of `marked_bonus` when the whole token also reads as
    /// romaji: then the "marks" are ordinary romaji letters (Telex tone keys
    /// s f r x j, w, doubled vowels: masu -> máu, mori -> mỏi, sono -> sôn,
    /// wa -> ưa) and prove nothing. VNI digits and tokens romaji can't read
    /// (ddi, nguoiwf) keep the full bonus.
    pub marked_romaji_bonus: i32,
    /// For such a romaji-like marked token, the marks still name one exact
    /// syllable: cost += marked_share * ln((plain + 1) / (marked + 1)), the
    /// counts of its unmarked spelling and of this marked form. tỏi (3) is
    /// rare among the toi spellings (12k, mostly tôi), so `tori` stays 鳥.
    pub marked_share: f32,
    /// Bonus when a syllable follows another Vietnamese syllable.
    pub chain_bonus: i32,
    /// Bonus for a syllable when the sentence already has Vietnamese.
    pub context_bonus: i32,
    /// Bonus for a syllable that is the whole input (optionally followed by
    /// punctuation): a one-word message has no neighbour to give it the
    /// chain bonus, so without this short unmarked words (da, do, o, se)
    /// lose to cheap Japanese particles. Japanese still wins when it is
    /// ahead by more than this; Tab and Shift+Space still offer it.
    pub alone_bonus: i32,
    /// Weight of the syllable word-pair model.
    pub pair_k: f32,
    /// A token that is neither Vietnamese nor romaji, kept as typed:
    /// lit_base + lit_char per letter.
    pub lit_base: i32,
    pub lit_char: i32,
    /// English words (the EN + JA list in jpk.dict) that romaji can also
    /// read (engine -> 演技ね, machine, remote) are kept as typed too, if
    /// they have at least `english_min_len` letters. Shorter ones (no, to,
    /// are, made, game) stay with Japanese. Cost: english_base +
    /// english_log * ln(rank + 2).
    pub english_min_len: usize,
    pub english_base: i32,
    pub english_log: f32,
    /// Cost of a common English word of any length that goes on an English
    /// phrase ("still use"), see `goes_on_english`.
    pub english_phrase: i32,
}

impl Default for ViParams {
    fn default() -> Self {
        ViParams {
            base: 2500,
            log: 450.0,
            unknown_rank: 5000,
            marked_bonus: 3000,
            marked_romaji_bonus: 0,
            marked_share: 450.0,
            // Tuned on tests/vi + the Japanese held-out set (tests/vi_eval.py):
            // 2500 left 2% of unmarked words as Japanese particles (no -> の).
            chain_bonus: 4500,
            context_bonus: 800,
            // Same push a Vietnamese neighbour gives (chain_bonus).
            alone_bonus: 4500,
            pair_k: 200.0,
            lit_base: 6000,
            lit_char: 1500,
            english_min_len: 5,
            english_base: 2500,
            english_log: 450.0,
            english_phrase: -12000,
        }
    }
}

/// Vietnamese data: syllable frequency list and word-pair model, both keyed
/// on the unmarked spelling (`data/vi/syllables.tsv`, `data/vi/vi.lm`, made
/// by `jpk train-vi`).
pub struct Vietnamese {
    pub params: ViParams,
    /// Unmarked syllable -> id (= rank in the frequency list).
    pub ids: HashMap<String, u32>,
    /// Count of each unmarked syllable, by id.
    pub counts: Vec<u32>,
    /// Count of each marked syllable (`marked.tsv`, optional).
    pub marked: HashMap<String, u32>,
    pub lm: Option<Lm>,
    pub lm_params: LmParams,
    /// The user's Telex settings.
    pub telex: viet::TelexOptions,
}

impl Default for Vietnamese {
    fn default() -> Self {
        Vietnamese {
            params: ViParams::default(),
            ids: HashMap::new(),
            counts: Vec::new(),
            marked: HashMap::new(),
            lm: None,
            lm_params: LmParams { k: 1.0, k_skip: 0.0, lo: -1.0, hi: 4.0, min_count: 3 },
            telex: viet::TelexOptions::default(),
        }
    }
}

/// A marked syllable with a higher count is an everyday Vietnamese word.
const EVERYDAY: u32 = 50;

pub const SYLLABLES_FILE: &str = "syllables.tsv";
pub const LM_FILE: &str = "vi.lm";
pub const MARKED_FILE: &str = "marked.tsv";

impl Vietnamese {
    /// Load `syllables.tsv` (required) and `vi.lm` (optional) from `dir`.
    pub fn load(dir: &Path) -> io::Result<Vietnamese> {
        let text = std::fs::read_to_string(dir.join(SYLLABLES_FILE))?;
        let rows = |text: &str| -> Vec<(String, u32)> {
            text.lines()
                .filter_map(|l| {
                    let mut f = l.split('\t');
                    let w = f.next().filter(|w| !w.is_empty())?;
                    Some((w.to_string(), f.next().and_then(|c| c.parse().ok()).unwrap_or(0)))
                })
                .collect()
        };
        let plain = rows(&text);
        let ids: HashMap<String, u32> = plain.iter().enumerate().map(|(i, (w, _))| (w.clone(), i as u32)).collect();
        let counts = plain.iter().map(|&(_, c)| c).collect();
        // The file may place tones the old way (hòa); `decode` gives hoà.
        let mut marked: HashMap<String, u32> = HashMap::new();
        for (w, count) in std::fs::read_to_string(dir.join(MARKED_FILE)).map(|t| rows(&t)).unwrap_or_default() {
            *marked.entry(viet::respell(&w)).or_insert(0) += count;
        }
        let mut v = Vietnamese { ids, counts, marked, ..Default::default() };
        if let Ok(lm) = Lm::load(&dir.join(LM_FILE)) {
            if lm.uni.len() == v.ids.len() + 2 {
                v.lm = Some(lm);
            }
        }
        Ok(v)
    }

    fn rank(&self, plain: &str) -> u32 {
        self.ids.get(plain).copied().unwrap_or(self.params.unknown_rank)
    }
}

impl Engine {
    /// The typed token [s, e) when s starts a run of letters/digits and e
    /// ends it: Vietnamese syllables only ever fill a whole token.
    /// `lim` is the next typed space (or the end of the input).
    fn vi_run(chars: &[char], sp: &[bool], s: usize, lim: usize) -> Option<(usize, bool)> {
        if s > 0 && !sp[s] && chars[s - 1].is_ascii_alphanumeric() {
            return None;
        }
        if !chars[s].is_ascii_alphabetic() {
            return None;
        }
        let mut e = s;
        while e < lim && chars[e].is_ascii_alphanumeric() {
            e += 1;
        }
        // Closing punctuation up to the space or the end: a Vietnamese typist
        // writes "hora, hozon". Anything else after the token (stand-up,
        // VN/JP, hora,hozonryou, haro-,) may be Japanese romaji running on.
        let closed = chars[e..lim]
            .iter()
            .all(|c| matches!(c, '.' | ',' | '?' | '!' | ';' | ':' | ')' | ']' | '}' | '"' | '\'' | '*' | '`'));
        Some((e, closed))
    }

    /// Vietnamese nodes starting at `s`: the token as a syllable, or kept as
    /// typed when it is neither Vietnamese nor romaji.
    pub(super) fn vi_nodes(&self, scan: &Scan, s: usize, lim: usize, nodes: &mut Vec<Node>, starts: &mut Vec<u32>) {
        let chars = scan.chars;
        // don't, we're: English in any pair, never romaji around an apostrophe.
        if chars[s].is_ascii_alphabetic() {
            if let Some(e) = self.contraction_end(chars, scan.sp, s, lim) {
                starts.push(nodes.len() as u32);
                nodes.push(Node { s: s as u16, e: e as u16, lid: POS_NOUN, rid: POS_NOUN, cost: self.vi.params.english_base, kind: Kind::Lit, out: Out::Span });
            }
        }
        let Some((e, closed)) = Self::vi_run(chars, scan.sp, s, lim) else { return };
        // Running on, only a token romaji can't read is safe to claim.
        if !closed && scan.reach[s * scan.w + e] {
            return;
        }
        let p = &self.vi.params;
        let token: String = chars[s..e].iter().collect();
        // The keys spell a marked syllable that Vietnamese text never uses, and
        // an English word: Meet, not Mêt; test, not tét.
        let lower = token.to_ascii_lowercase();
        let english_rank = self.dict.english.get(lower.as_str()).copied();
        let common = english_rank.is_some_and(|r| r < self.en.params.token_max_rank);
        let read = viet::read(&token, self.vi.telex);
        let romaji = scan.reach[s * scan.w + e];
        let context = if closed && romaji && (read.is_some() || common) {
            self.vi_context(scan, s)
        } else {
            None
        };
        let japanese_noun = if common && context == Some(Kind::Vi) && read.is_none() {
            starts.iter().map(|&i| &nodes[i as usize])
                .filter(|nd| nd.kind == Kind::Ja && nd.e as usize == e && nd.lid == POS_NOUN && nd.rid == POS_NOUN)
                .map(|nd| nd.cost).min()
        } else {
            None
        };
        let mut push = |kind: Kind, cost: i32, out: Out| {
            starts.push(nodes.len() as u32);
            nodes.push(Node { s: s as u16, e: e as u16, lid: POS_NOUN, rid: POS_NOUN, cost, kind, out });
        };
        if closed && common && self.goes_on_english(chars, scan.sp, s, &token, read.as_ref()) {
            push(Kind::Lit, p.english_phrase, Out::Span);
        }
        let by_marks = read.is_some();
        let syllable = read.filter(|syl| {
            !(syl.marked && common && token.len() > 2 && !self.vi.marked.is_empty() && !self.vi.marked.contains_key(&syl.text.to_lowercase()))
        });
        let by_marks = by_marks && syllable.is_none();
        if let Some(syl) = syllable {
            let rank = self.vi.rank(&syl.plain);
            let mut cost = p.base + (p.log * ((rank as f32) + 2.0).ln()) as i32;
            let undo = syl.marked && romaji && viet::undoes_mark(&token, self.vi.telex);
            // A short Telex vowel at the word edge (too -> tô) or its
            // explicit undo (tooo -> too) can start a switch out of Japanese.
            let edge_mark = closed && romaji && lower.len() <= 4
                && (lower.starts_with("dd") || lower.ends_with("oo") || lower.ends_with("ee") || lower.ends_with("aa"))
                && self.is_everyday(&syl);
            if syl.marked {
                if romaji && !edge_mark && !undo {
                    cost -= p.marked_romaji_bonus;
                    if !self.vi.marked.is_empty() {
                        let plain = self.vi.ids.get(&syl.plain).map_or(0, |&i| self.vi.counts[i as usize]);
                        let mine = self.vi.marked.get(&syl.text.to_lowercase()).copied().unwrap_or(0);
                        cost += (p.marked_share * ((plain as f32 + 1.0) / (mine as f32 + 1.0)).ln().max(0.0)) as i32;
                    }
                } else {
                    cost -= p.marked_bonus;
                }
            }
            if s == 0 && lim == chars.len() {
                cost -= p.alone_bonus;
            }
            match context {
                Some(Kind::Vi) => cost -= 1500,
                Some(Kind::Ja) if !edge_mark && !undo => cost += p.chain_bonus,
                _ => {}
            }
            push(Kind::Vi, cost, Out::Vi);
            return;
        }
        let len = e - s;
        let has_up = scan.upper[e] > scan.upper[s];
        if let Some(rank) = english_rank.filter(|_| len >= p.english_min_len || by_marks) {
            let mut cost = p.english_base + (p.english_log * ((rank as f32) + 2.0).ln()) as i32;
            // Prefer one English term over a Japanese split (token -> と剣),
            // but not over a clearly cheaper Japanese noun (sushi -> 寿司).
            if common && context == Some(Kind::Vi) && !japanese_noun.is_some_and(|c| c + p.context_bonus <= cost) {
                cost -= 2000;
            }
            push(Kind::Lit, cost, Out::Span);
        } else if len >= 2 && (has_up || !scan.reach[s * scan.w + e]) {
            let bonus = if has_up && english_rank.is_some() { p.lit_char } else { 0 };
            push(Kind::Lit, p.lit_base + p.lit_char * len as i32 - bonus, Out::Span);
        }
    }

    /// Ambiguous particles don't establish a language. Look back just far
    /// enough to see past them, allowing a Japanese term inside Vietnamese.
    fn vi_context(&self, scan: &Scan, mut at: usize) -> Option<Kind> {
        let mut japanese = 0;
        for _ in 0..5 {
            let end = at;
            let Some((word, start)) = Self::token_before(scan.chars, scan.sp, at) else { break };
            at = start;
            if !word.is_ascii() || word.is_empty() {
                continue;
            }
            let first = start + scan.chars[start..end].iter().take_while(|c| c.is_ascii_punctuation()).count();
            let romaji = scan.reach[first * scan.w + first + word.len()];
            if let Some(syl) = viet::read(&word, self.vi.telex) {
                if !romaji {
                    return Some(Kind::Vi);
                }
                if !syl.marked || self.is_everyday(&syl) || self.vi.marked.is_empty() {
                    continue;
                }
            }
            if romaji && word.len() > 1 {
                japanese += 1;
                if japanese == 2 {
                    break;
                }
            }
        }
        (japanese > 0).then_some(Kind::Ja)
    }

    /// Whether the English word at `s` goes on an English phrase, so that it is
    /// neither Japanese (use, name, some) nor Telex (is, of, there). Only what
    /// is before it counts: a finished word must not change with the next one.
    fn goes_on_english(&self, chars: &[char], sp: &[bool], s: usize, token: &str, read: Option<&viet::Syllable>) -> bool {
        if !self.may_be_english(token) {
            return false;
        }
        // We, Some: Japanese has no capitals.
        if read.is_none() && token.starts_with(|c: char| c.is_ascii_uppercase()) {
            return true;
        }
        let lower = token.to_ascii_lowercase();
        if self.is_pronoun(chars, sp, s, &lower) {
            return true;
        }
        // Not every word that clashes: Nuts is Nút and Cats is Cát.
        if matches!(token, "This" | "There" | "If" | "Is" | "Or") && Self::starts_sentence(chars, sp, s) {
            return true;
        }
        let needed = match read {
            Some(syl) if self.is_everyday(syl) => 5,
            None if lower == "made" => 3, // まで
            _ if matches!(lower.as_str(), "to" | "no" | "he") => 3, // と の へ
            _ => 2,
        };
        self.english_before(chars, sp, s) >= needed
    }

    /// Whether no word comes before `s` in its sentence (an opening quote may).
    fn starts_sentence(chars: &[char], sp: &[bool], mut s: usize) -> bool {
        while let Some((word, start)) = Self::token_before(chars, sp, s) {
            if !word.is_empty() {
                return false;
            }
            s = start;
        }
        true
    }

    /// "we" is never ウェ, nor is the "you" of "thank you" 用.
    fn is_pronoun(&self, chars: &[char], sp: &[bool], s: usize, word: &str) -> bool {
        word == "we"
            || word == "you" && Self::token_before(chars, sp, s).is_some_and(|(before, _)| self.may_be_english(&before) && !self.is_romaji(&before))
    }

    /// Whether this is marked, and a word of any Vietnamese text: bên, thể and
    /// cả are, but í, ò and ú are hardly ever.
    fn is_everyday(&self, syl: &viet::Syllable) -> bool {
        syl.marked && self.vi.marked.get(&syl.text.to_lowercase()).is_some_and(|&n| n > EVERYDAY)
    }

    /// A common English word. The list also has pieces of Japanese (ha, de, ta).
    fn may_be_english(&self, word: &str) -> bool {
        let lower = word.to_ascii_lowercase();
        self.is_common_english(&lower) && (lower.len() > 2 || !self.is_romaji(&lower) || DEFAULT_SHORT_EN.split(' ').any(|w| w == lower))
    }

    /// The word before the one at `s`, without its punctuation, and where it
    /// starts. `None` at the start of a sentence.
    fn token_before(chars: &[char], sp: &[bool], s: usize) -> Option<(String, usize)> {
        let start = (0..s).rev().find(|&i| i == 0 || sp[i])?;
        let token: String = chars[start..s].iter().collect();
        let word = token.trim_matches(|c: char| c.is_ascii_punctuation());
        (!token.ends_with(['.', '?', '!'])).then(|| (word.to_string(), start))
    }

    /// How sure it is that the text right before `s` is English, from 0 to 5: 2
    /// for each word that is only English, and 1 if there are others that are
    /// also Vietnamese or Japanese. Those alone prove nothing.
    fn english_before(&self, chars: &[char], sp: &[bool], s: usize) -> u32 {
        let (mut sure, mut maybe) = (0, 0);
        let mut at = s;
        while let Some((word, start)) = Self::token_before(chars, sp, at).filter(|_| sure < 5) {
            at = start;
            if !word.bytes().any(|b| b.is_ascii_alphabetic()) {
                continue; // numbers and dashes say nothing
            }
            let plain = word.replace('\'', "");
            let read = viet::read(&word, self.vi.telex);
            let vietnamese = read.as_ref().is_some_and(|syl| !syl.marked || self.is_everyday(&syl));
            if word == "I" {
                sure += 3;
            } else if plain.len() < word.len() && plain.bytes().all(|b| b.is_ascii_alphabetic()) {
                sure += 2; // don't, we're
            } else if self.may_be_english(&word) {
                // The, Can: a capital only counts for these where all words have one.
                let capital = word.starts_with(|c: char| c.is_ascii_uppercase()) && (!vietnamese || Self::token_before(chars, sp, start).is_none());
                if capital || !vietnamese && !self.is_romaji(&word) || self.is_pronoun(chars, sp, start, &word) {
                    sure += 2;
                } else {
                    maybe = 1;
                }
            } else if read.is_some() || self.is_romaji(&word) {
                break;
            } else if self.is_english(&word) {
                sure += 2;
            } // else a name, or English that the list lacks (backspace)
        }
        if sure == 0 { 0 } else { sure + maybe }
    }

    /// Output text of a Vietnamese node.
    pub(super) fn vi_text(&self, chars: &[char], s: usize, e: usize) -> String {
        let token: String = chars[s..e].iter().collect();
        viet::read(&token, self.vi.telex).map(|x| x.text).unwrap_or(token)
    }

    pub(super) fn vi_id(&self, nd: &Node, chars: &[char], buf: &mut String) -> (u32, bool) {
        if nd.kind != Kind::Vi {
            return (crate::lm::NO_SID, false);
        }
        buf.clear();
        buf.extend(&chars[nd.s as usize..nd.e as usize]);
        let id = viet::read(buf, self.vi.telex).and_then(|x| self.vi.ids.get(&x.plain).copied()).unwrap_or(crate::lm::NO_SID);
        (id, false)
    }

    #[inline]
    pub(super) fn vi_pair(&self, lm: &Lm, a: (u32, bool), b: (u32, bool)) -> i32 {
        (lm.delta(a.0, b.0, &self.vi.lm_params) as f32 * self.vi.params.pair_k) as i32
    }

    /// The typed letters [s, e) read as Vietnamese, or as typed (some, use) if
    /// they are no syllable.
    pub(super) fn vi_reading(&self, chars: &[char], s: usize, e: usize) -> Option<String> {
        let token: String = chars[s..e].iter().collect();
        match viet::read(&token, self.vi.telex) {
            Some(syllable) => Some(syllable.text),
            None => token.bytes().all(|b| b.is_ascii_alphabetic()).then_some(token),
        }
    }

    /// For a word that Japanese can't read: with its marks or as typed,
    /// whichever `text` is not (ì, if). The letters must be an English word:
    /// Shift+Space hit by accident must not turn không into khoong.
    pub(super) fn vi_other(&self, chars: &[char], s: usize, e: usize, text: &str) -> Option<String> {
        if self.word_lang != WordLang::Vietnamese {
            return None;
        }
        let token: String = chars[s..e].iter().collect();
        if token != text {
            return self.is_common_english(&token).then_some(token);
        }
        viet::read(&token, self.vi.telex).map(|x| x.text)
    }

    /// Whether a learned word is only the Telex keys of a Vietnamese one
    /// (khoong). Shift+Space used to teach these; they are ignored.
    pub(super) fn is_raw_telex(&self, key: &str, surface: &str) -> bool {
        self.word_lang == WordLang::Vietnamese
            && key == surface
            && !self.is_common_english(key)
            && viet::read(key, self.vi.telex).is_some_and(|syl| syl.marked)
    }

    /// Whether this can be a Vietnamese word in the active pair.
    pub fn is_vietnamese(&self, word: &str) -> bool {
        self.word_lang == WordLang::Vietnamese && viet::read(word, self.vi.telex).is_some()
    }
}

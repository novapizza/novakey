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
        }
    }
}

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
        let mut push = |kind: Kind, cost: i32, out: Out| {
            starts.push(nodes.len() as u32);
            nodes.push(Node { s: s as u16, e: e as u16, lid: POS_NOUN, rid: POS_NOUN, cost, kind, out });
        };
        // The keys spell a marked syllable that Vietnamese text never uses, and
        // an English word: Meet, not Mêt; test, not tét.
        let english_rank = self.dict.english.get(token.to_ascii_lowercase().as_str()).copied();
        let common = english_rank.is_some_and(|r| r < self.en.params.token_max_rank);
        let syllable = viet::decode(&token).filter(|syl| {
            !(syl.marked && common && token.len() > 2 && !self.vi.marked.is_empty() && !self.vi.marked.contains_key(&syl.text.to_lowercase()))
        });
        let by_marks = syllable.is_none() && viet::decode(&token).is_some();
        if let Some(syl) = syllable {
            let rank = self.vi.rank(&syl.plain);
            let mut cost = p.base + (p.log * ((rank as f32) + 2.0).ln()) as i32;
            if syl.marked {
                if scan.reach[s * scan.w + e] {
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
            push(Kind::Vi, cost, Out::Vi);
            return;
        }
        let len = e - s;
        let has_up = scan.upper[e] > scan.upper[s];
        if let Some(rank) = english_rank.filter(|_| len >= p.english_min_len || by_marks) {
            push(Kind::Lit, p.english_base + (p.english_log * ((rank as f32) + 2.0).ln()) as i32, Out::Span);
        } else if len >= 2 && (has_up || !scan.reach[s * scan.w + e]) {
            push(Kind::Lit, p.lit_base + p.lit_char * len as i32, Out::Span);
        }
    }

    /// Output text of a Vietnamese node.
    pub(super) fn vi_text(chars: &[char], s: usize, e: usize) -> String {
        let token: String = chars[s..e].iter().collect();
        viet::decode(&token).map(|x| x.text).unwrap_or(token)
    }

    pub(super) fn vi_id(&self, nd: &Node, chars: &[char], buf: &mut String) -> (u32, bool) {
        if nd.kind != Kind::Vi {
            return (crate::lm::NO_SID, false);
        }
        buf.clear();
        buf.extend(&chars[nd.s as usize..nd.e as usize]);
        let id = viet::decode(buf).and_then(|x| self.vi.ids.get(&x.plain).copied()).unwrap_or(crate::lm::NO_SID);
        (id, false)
    }

    #[inline]
    pub(super) fn vi_pair(&self, lm: &Lm, a: (u32, bool), b: (u32, bool)) -> i32 {
        (lm.delta(a.0, b.0, &self.vi.lm_params) as f32 * self.vi.params.pair_k) as i32
    }

    /// The typed letters [s, e) read as Vietnamese, if they are a syllable.
    pub(super) fn vi_reading(&self, chars: &[char], s: usize, e: usize) -> Option<String> {
        let token: String = chars[s..e].iter().collect();
        viet::decode(&token).map(|x| x.text)
    }
}

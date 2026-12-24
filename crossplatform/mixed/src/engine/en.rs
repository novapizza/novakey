//! English: words kept as typed next to Japanese, and the rules that decide
//! when typed letters are English (word list, spaces, short words, chains).

use super::*;

/// English tuning parameters.
#[derive(Clone, Debug)]
pub struct EnParams {
    /// English word cost = base + log * ln(rank + 2)
    pub base: i32,
    pub log: f32,
    /// Added when the English span could also be read as romaji.
    pub parsable_penalty: i32,
    /// Extra cost for the サ変 variant of an English word.
    pub sahen_extra: i32,
    /// Unknown ASCII word (not in English list, not romaji): base + per char.
    pub unk_base: i32,
    pub unk_char: i32,
    /// Literal span containing uppercase (APIs, iPhone, GitHub).
    pub upper_base: i32,
    pub upper_lower_char: i32,
    /// Bonus when an English word directly follows another English word
    /// ("good idea", "machine learning").
    pub chain_bonus: i32,
    /// Bonus for an English word when the sentence already has an English
    /// word earlier on the path: the user is typing in mixed mode.
    pub context_bonus: i32,
    /// Penalty when an orphaned Japanese piece (at the start, or right after
    /// English, a number or a symbol) and the English word right after it
    /// together spell a known English word (の+where = nowhere, ご+at = goat):
    /// the user almost certainly typed the long word. A piece attached to
    /// Japanese before it (明日の + where) is left alone.
    pub split_penalty: i32,
    /// Short English function words that also read as romaji (a, I, no, to,
    /// in...). They enter the lattice as English, but pay
    /// `short_tail_penalty` unless the next word is English too, so
    /// "no one" / "a lot" can stay English while 明日の+meeting keeps の.
    /// Words that do not read as romaji are ignored here (they are always
    /// English already).
    pub short_words: Vec<String>,
    /// Extra cost on every short English node.
    pub short_extra: i32,
    /// Charged when a short English word is followed by a non-English word
    /// or ends the sentence.
    pub short_tail_penalty: i32,
    /// Spaces as an English signal. Japanese is typed without spaces, so a
    /// known English word that fills a whole space-delimited token ("no" in
    /// "kyouha no one ga") gets `token_bonus`, and a short English word in
    /// that position does not pay the tail penalty.
    /// `token_mode`: 0 = off; 1 = a typed space on both sides; 2 = the start
    /// or end of the input also counts as a side, with at least one typed
    /// space.
    pub token_bonus: i32,
    pub token_mode: u8,
    /// Only English words at least this common (list rank below this) get
    /// `token_bonus`: the list also holds romanised Japanese (ashita, sensei).
    pub token_max_rank: u32,
    /// Short English words that are also Japanese particles (no = の,
    /// to = と, he = へ). They are English only as a whole space-delimited
    /// token; attached to a word ("meetingto lunch") they stay particles.
    pub short_iso_only: Vec<String>,
    /// `token_bonus` for those particle-like words. Smaller, so that after a
    /// noun ("API no response") の can still win on grammar.
    pub token_bonus_particle: i32,
    /// With an English word-pair model: an English→English step where either
    /// word is particle-like (no, to, he) gets no flat chain bonus; the pair
    /// score, weighted by `pair_k_particle`, decides instead ("nice to
    /// meet" vs "meeting to lunch"). Other English pairs keep the chain bonus
    /// and add the pair score weighted by `pair_k`.
    pub pair_k: f32,
    pub pair_k_particle: f32,
    /// Flat cost on a particle-like English step, replacing the chain bonus.
    pub particle_step: i32,
    /// With the pair model, particle-like words may be English without
    /// spaces too ("daytospeak"); the pair score has to carry them.
    pub particle_unspaced: bool,
    /// Longest English word tried, in letters.
    pub max_len: usize,
}

impl Default for EnParams {
    fn default() -> Self {
        EnParams {
            base: 2500,
            log: 450.0,
            parsable_penalty: 2500,
            sahen_extra: 300,
            unk_base: 6000,
            unk_char: 1500,
            upper_base: 3000,
            upper_lower_char: 2500,
            chain_bonus: 2500,
            context_bonus: 800,
            split_penalty: 3000,
            short_words: DEFAULT_SHORT_EN.split_whitespace().map(String::from).collect(),
            short_extra: 0,
            short_tail_penalty: 3000,
            token_bonus: 3000,
            token_mode: 2,
            token_max_rank: 20000,
            short_iso_only: ["no", "to", "he"].iter().map(|w| w.to_string()).collect(),
            token_bonus_particle: 1000,
            pair_k: 200.0,
            pair_k_particle: 1200.0,
            particle_step: -1500,
            particle_unspaced: true,
            max_len: 30,
        }
    }
}

/// English as the word language: its parameters and word-pair model. The
/// word list itself lives in the dictionary pack (`Dict::english`).
pub struct English {
    pub params: EnParams,
    /// English word-pair model (ids are English-list ranks).
    pub lm: Option<Lm>,
    pub lm_params: LmParams,
}

impl Default for English {
    fn default() -> Self {
        English {
            params: EnParams::default(),
            lm: None,
            lm_params: LmParams { k: 1.0, k_skip: 0.0, lo: -1.0, hi: 4.0, min_count: 20 },
        }
    }
}

impl Engine {
    pub(super) fn en_cost(&self, rank: u32) -> i32 {
        self.en.params.base + (self.en.params.log * ((rank as f32) + 2.0).ln()) as i32
    }

    /// English-list id of an English node, and whether it is particle-like.
    pub(super) fn en_id(&self, nd: &Node, chars: &[char], buf: &mut String) -> (u32, bool) {
        if nd.kind != Kind::En || !matches!(nd.out, Out::Span | Out::User(_)) {
            return (crate::lm::NO_SID, false);
        }
        buf.clear();
        buf.extend(chars[nd.s as usize..nd.e as usize].iter().map(|c| c.to_ascii_lowercase()));
        let id = self.dict.english.get(buf.as_str()).copied().unwrap_or(crate::lm::NO_SID);
        let particle = buf.len() <= 2 && self.en.params.short_iso_only.iter().any(|w| w == buf);
        (id, particle)
    }

    /// Extra cost of English word `b` right after English word `a`, on top
    /// of the flat chain bonus (which the caller has already applied).
    #[inline]
    pub(super) fn en_pair(&self, lm: &Lm, a: (u32, bool), b: (u32, bool)) -> i32 {
        let p = &self.en.params;
        let raw = lm.delta(a.0, b.0, &self.en.lm_params) as f32; // = -clamped PMI
        if a.1 || b.1 {
            p.chain_bonus + p.particle_step + (raw * p.pair_k_particle) as i32
        } else {
            (raw * p.pair_k) as i32
        }
    }

    /// The typed letters [s, e) as English: one known word, or up to three
    /// common words ("tobe" -> "to be"), or else exactly as typed.
    pub(super) fn en_reading(&self, chars: &[char], s: usize, e: usize) -> Option<String> {
        let span = &chars[s..e];
        if span.is_empty() || !span.iter().all(|c| c.is_ascii_alphabetic()) {
            return None;
        }
        let typed: String = span.iter().collect();
        let lower = typed.to_ascii_lowercase();
        if self.dict.english.contains_key(lower.as_str()) || span.iter().any(|c| c.is_ascii_uppercase()) {
            return Some(typed);
        }
        // best[i] = (cost, words, split point) for the first i letters
        let n = lower.len();
        if n > 16 {
            return Some(typed);
        }
        let mut best = [None::<(i32, u8, usize)>; 17];
        best[0] = Some((0, 0, 0));
        for i in 0..n {
            let Some((c, w, _)) = best[i] else { continue };
            if w >= 3 {
                continue;
            }
            for j in i + 1..=n.min(i + 8) {
                if let Some(&rank) = self.dict.english.get(&lower[i..j]) {
                    if rank < 5000 {
                        let v = c + self.en_cost(rank) + 2000;
                        if best[j].is_none_or(|b| v < b.0) {
                            best[j] = Some((v, w + 1, i));
                        }
                    }
                }
            }
        }
        if best[n].is_none() {
            return Some(typed);
        }
        let mut cuts = Vec::new();
        let mut j = n;
        while j > 0 {
            let i = best[j].unwrap().2;
            cuts.push((i, j));
            j = i;
        }
        cuts.reverse();
        Some(cuts.iter().map(|&(i, j)| &typed[i..j]).collect::<Vec<_>>().join(" "))
    }

    /// Whether a pick for this typed key is learned only for the word before
    /// it (short words that are both English and Japanese).
    pub(super) fn en_ctx_only_key(&self, key: &str) -> bool {
        key.len() <= 2 && self.en.params.short_words.iter().any(|w| w == key)
    }

    /// Whether [s, e) is a whole space-delimited token (see `token_mode`).
    pub(super) fn isolated(&self, s: usize, e: usize, sp: &[bool]) -> bool {
        let n = sp.len() - 1;
        match self.en.params.token_mode {
            1 => sp[s] && sp[e],
            2 => (sp[s] || s == 0) && (sp[e] || e == n) && (sp[s] || sp[e]),
            _ => false,
        }
    }

    pub(super) fn en_is_short(&self, nd: &Node, chars: &[char], sp: &[bool]) -> bool {
        if nd.kind != Kind::En || nd.e - nd.s > 2 || !matches!(nd.out, Out::Span) {
            return false;
        }
        if self.isolated(nd.s as usize, nd.e as usize, sp) {
            return false;
        }
        let w = &chars[nd.s as usize..nd.e as usize];
        self.en.params.short_words.iter().any(|x| x.len() == w.len() && x.chars().zip(w).all(|(a, b)| a == b.to_ascii_lowercase()))
    }

    /// Keep only the short English words that read as romaji: the others
    /// are plain English words already and must not pay the tail penalty.
    pub fn set_short_en_words(&mut self, words: &[&str]) {
        let keep: Vec<String> = words.iter().map(|w| w.to_ascii_lowercase()).filter(|w| self.is_romaji(w)).collect();
        self.en.params.short_words = keep;
    }

    /// Whether input chars [a, b) are all letters and spell a known English
    /// word of at least 3 letters.
    pub(super) fn en_forms_word(&self, chars: &[char], a: usize, b: usize) -> bool {
        if b < a + 3 || b - a > self.en.params.max_len || !chars[a..b].iter().all(|c| c.is_ascii_alphabetic()) {
            return false;
        }
        let w: String = chars[a..b].iter().map(|c| c.to_ascii_lowercase()).collect();
        self.dict.english.contains_key(w.as_str())
    }

    /// English nodes starting at `s`: known English words, unknown ASCII
    /// words that can't be romaji, and capitalised literals (step 3).
    pub(super) fn en_nodes(&self, scan: &Scan, s: usize, lim: usize, nodes: &mut Vec<Node>, starts: &mut Vec<u32>, lower: &mut String) {
        let p = &self.en.params;
        let (chars, upper, reach, w, sp) = (scan.chars, scan.upper, scan.reach, scan.w, scan.sp);
        let c0 = chars[s];
        let mut push = |nodes: &mut Vec<Node>, nd: Node| {
            starts.push(nodes.len() as u32);
            nodes.push(nd);
        };

        // 3. English words, unknown ASCII words, uppercase literals.
        if c0.is_ascii_alphabetic() {
            lower.clear();
            let max_e = lim.min(s + p.max_len);
            // An unknown ASCII run must not swallow a known word ("bugwofix").
            let known_at_s = {
                let mut l = String::new();
                let mut found = false;
                for &ch in chars[s..max_e].iter() {
                    if !ch.is_ascii_alphabetic() {
                        break;
                    }
                    l.push(ch.to_ascii_lowercase());
                    if l.len() >= 3 && self.dict.english.contains_key(l.as_str()) {
                        found = true;
                        break;
                    }
                }
                found
            };
            let mut e = s;
            while e < max_e && chars[e].is_ascii_alphabetic() {
                lower.push(chars[e].to_ascii_lowercase());
                e += 1;
                let len = e - s;
                let has_up = upper[e] > upper[s];
                let parsable = reach[s * w + e];
                let mut add = |nodes: &mut Vec<Node>, cost: i32| {
                    push(
                        nodes,
                        Node { s: s as u16, e: e as u16, lid: POS_NOUN, rid: POS_NOUN, cost, kind: Kind::En, out: Out::Span },
                    );
                    push(
                        nodes,
                        Node {
                            s: s as u16,
                            e: e as u16,
                            lid: POS_SAHEN,
                            rid: POS_SAHEN,
                            cost: cost + p.sahen_extra,
                            kind: Kind::En,
                            out: Out::Span,
                        },
                    );
                };
                let known = self.dict.english.get(lower.as_str()).copied();
                if len == 1 && known.is_none() {
                    continue;
                }
                // A known English word filling a whole space-delimited token.
                let tok = if known.is_some_and(|r| r < p.token_max_rank) && self.isolated(s, e, sp) {
                    if len <= 2 && p.short_iso_only.contains(lower) {
                        p.token_bonus_particle
                    } else {
                        p.token_bonus
                    }
                } else {
                    0
                };
                let mut short = len <= 2 && known.is_some() && p.short_words.contains(lower);
                let iso_only = short
                    && !has_up
                    && !(p.particle_unspaced && self.en.lm.is_some())
                    && p.short_iso_only.contains(lower)
                    && !self.isolated(s, e, sp);
                if iso_only {
                    short = false;
                }
                if has_up && len == 1 {
                    // A lone capital is English only if it is a short word ("I").
                    if short {
                        add(nodes, self.en_cost(known.unwrap()) + p.short_extra - tok);
                    }
                } else if has_up {
                    // Capitalised spans (API, GitHub, iPhone) stay literal. Cost grows
                    // with the lowercase tail after the last capital, so "APIno"
                    // splits into "API" + の.
                    let last_up = (s..e).rev().find(|&i| chars[i].is_ascii_uppercase()).unwrap_or(s);
                    let tail = (e - 1 - last_up) as i32;
                    let mut cost = p.upper_base + tail * p.upper_lower_char;
                    if let Some(rank) = known {
                        cost = cost.min(self.en_cost(rank));
                    }
                    if len >= 2 {
                        add(nodes, cost - tok);
                    }
                } else if let Some(rank) = known {
                    if len < 3 && parsable && short {
                        // Short function word: competes with Japanese; the
                        // tail penalty in the search keeps it English only
                        // before more English.
                        add(nodes, self.en_cost(rank) + p.short_extra - tok);
                    } else if len >= 3 || !parsable {
                        // Words that also read as romaji pay a penalty that shrinks
                        // with length: long coincidences are rarer.
                        let pen = if parsable {
                            (p.parsable_penalty - 300 * (len as i32 - 3)).max(0)
                        } else {
                            0
                        };
                        add(nodes, self.en_cost(rank) + pen - tok);
                    }
                } else if !parsable && len >= 3 && !known_at_s {
                    add(nodes, p.unk_base + len as i32 * p.unk_char);
                }
            }
        }
    }
}
